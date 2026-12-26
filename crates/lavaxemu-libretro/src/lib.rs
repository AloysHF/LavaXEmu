#[cfg(feature = "libnx")]
mod newlib;
// Used by newlib.rs, and tested on the host
#[cfg_attr(not(feature = "libnx"), allow(dead_code))]
mod switch_dirent;
#[cfg(all(
    feature = "libnx",
    not(all(target_arch = "aarch64", target_os = "linux"))
))]
compile_error!(
    "the libnx feature is only for the Switch build (aarch64-unknown-linux-gnu, see .gitlab-ci.yml)"
);

mod ffi;

use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    path::{Component, Path, PathBuf},
    ptr,
    sync::{Mutex, MutexGuard},
};

use ffi::*;
use lavaxemu_core::{DisplayTheme, Emulator, PointerState};

const FRAMES_PER_SECOND: f64 = 60.0;
const AUDIO_SAMPLE_RATE: f64 = 44_100.0;
const AUDIO_FRAMES_PER_VIDEO_FRAME: usize = 735;
/// Save-state envelope written in front of the emulator's own payload.
///
/// The payload keeps its existing layout; the envelope only makes foreign or
/// outdated states detectable before they are parsed as machine state.
const SAVE_STATE_MAGIC: [u8; 4] = *b"LVXS";
const SAVE_STATE_FORMAT: u32 = 1;
const SAVE_STATE_HEADER_LEN: usize = SAVE_STATE_MAGIC.len() + size_of::<u32>();
const SERIALIZED_STATE_CAPACITY: usize = 64 * 1024 * 1024 + 14 + SAVE_STATE_HEADER_LEN;

#[derive(Default)]
struct Callbacks {
    environment: EnvironmentCallback,
    video_refresh: VideoRefreshCallback,
    audio_sample_batch: AudioSampleBatchCallback,
    input_poll: InputPollCallback,
    input_state: InputStateCallback,
}

#[derive(Default)]
struct Core {
    callbacks: Callbacks,
    emulator: Option<Emulator>,
    video: Vec<u16>,
}

static CORE: Mutex<Core> = Mutex::new(Core {
    callbacks: Callbacks {
        environment: None,
        video_refresh: None,
        audio_sample_batch: None,
        input_poll: None,
        input_state: None,
    },
    emulator: None,
    video: Vec::new(),
});

fn core() -> MutexGuard<'static, Core> {
    CORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run `body`, turning a panic into `fallback`.
///
/// A panic must never unwind across the C ABI: the host would be torn down with
/// us. Swallowing it keeps the session recoverable and leaves a log entry.
fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned());
            log::error!("LavaXEmu libretro entry point panicked: {detail}");
            fallback
        }
    }
}

/// Frontend log sink installed through `RETRO_ENVIRONMENT_GET_LOG_INTERFACE`.
///
/// It lives outside `CORE` so logging while the core mutex is held cannot
/// deadlock. Native builds only: over wasm the callback cannot be called
/// safely (see `LogCallback`) and stderr carries the message instead.
#[cfg(not(target_os = "emscripten"))]
static FRONTEND_LOG: Mutex<LogCallback> = Mutex::new(None);

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_environment(callback: EnvironmentCallback) {
    guard((), || {
        core().callbacks.environment = callback;
        // Queried natively only; over wasm the interface is unusable, so
        // logging falls back to stderr.
        #[cfg(not(target_os = "emscripten"))]
        {
            let mut log = LogCallbackStruct { log: None };
            if call_environment(
                callback,
                ENVIRONMENT_GET_LOG_INTERFACE,
                ptr::from_mut(&mut log).cast(),
            ) {
                *FRONTEND_LOG
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = log.log;
            }
        }

        let mut support_no_game = false;
        call_environment(
            callback,
            ENVIRONMENT_SET_SUPPORT_NO_GAME,
            ptr::from_mut(&mut support_no_game).cast(),
        );
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_video_refresh(callback: VideoRefreshCallback) {
    guard((), || core().callbacks.video_refresh = callback);
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_audio_sample(_callback: AudioSampleCallback) {
    // LavaX has no audio hardware; the core only emits silence and does so
    // through the batch callback, so the single-sample callback is unused.
    guard((), || {});
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_audio_sample_batch(callback: AudioSampleBatchCallback) {
    guard((), || core().callbacks.audio_sample_batch = callback);
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_input_poll(callback: InputPollCallback) {
    guard((), || core().callbacks.input_poll = callback);
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_input_state(callback: InputStateCallback) {
    guard((), || core().callbacks.input_state = callback);
}

struct FrontendLogger;

impl log::Log for FrontendLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            log::Level::Error => LOG_ERROR,
            log::Level::Warn => LOG_WARN,
            log::Level::Info => LOG_INFO,
            log::Level::Debug | log::Level::Trace => LOG_DEBUG,
        };

        // EmulatorJS forwards stderr to the browser console.
        #[cfg(target_os = "emscripten")]
        {
            let _ = level;
            eprintln!("{}", record.args());
        }

        // The message itself is the format string, so percent signs in content
        // paths have to be escaped before reaching the frontend's printf.
        #[cfg(not(target_os = "emscripten"))]
        {
            let Ok(message) = CString::new(record.args().to_string().replace('%', "%%")) else {
                return;
            };
            let callback = *FRONTEND_LOG
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(callback) = callback {
                unsafe { callback(level, message.as_ptr()) };
            }
        }
    }

    fn flush(&self) {}
}

static LOGGER: FrontendLogger = FrontendLogger;

#[unsafe(no_mangle)]
pub extern "C" fn retro_init() {
    guard((), || {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Debug);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_deinit() {
    guard((), || {
        let mut core = core();
        core.emulator = None;
        core.video.clear();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_api_version() -> u32 {
    guard(API_VERSION, || API_VERSION)
}

#[unsafe(no_mangle)]
/// # Safety
/// `info` must be null or point to writable `SystemInfo` storage.
pub unsafe extern "C" fn retro_get_system_info(info: *mut SystemInfo) {
    guard((), || {
        let Some(info) = (unsafe { info.as_mut() }) else {
            return;
        };
        *info = SystemInfo {
            library_name: c"LavaXEmu".as_ptr(),
            library_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
            valid_extensions: c"lav|pac".as_ptr(),
            need_fullpath: true,
            block_extract: false,
        };
    });
}

#[unsafe(no_mangle)]
/// # Safety
/// `info` must be null or point to writable `SystemAvInfo` storage.
pub unsafe extern "C" fn retro_get_system_av_info(info: *mut SystemAvInfo) {
    guard((), || {
        let Some(info) = (unsafe { info.as_mut() }) else {
            return;
        };
        let core = core();
        let (width, height) = core
            .emulator
            .as_ref()
            .map(|emulator| {
                (
                    u32::from(emulator.display().width()),
                    u32::from(emulator.display().height()),
                )
            })
            .unwrap_or((240, 160));
        *info = SystemAvInfo {
            geometry: GameGeometry {
                base_width: width,
                base_height: height,
                max_width: 320,
                max_height: 240,
                aspect_ratio: width as f32 / height as f32,
            },
            timing: SystemTiming {
                fps: FRAMES_PER_SECOND,
                sample_rate: AUDIO_SAMPLE_RATE,
            },
        };
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_set_controller_port_device(port: u32, device: u32) {
    guard((), || {
        if port == 0 && !matches!(device, DEVICE_NONE | DEVICE_JOYPAD | DEVICE_KEYBOARD) {
            log::warn!("unsupported controller device {device} on port {port}");
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_get_region() -> u32 {
    guard(REGION_NTSC, || REGION_NTSC)
}

#[unsafe(no_mangle)]
/// # Safety
/// `info` and its referenced fields must remain valid for this call.
pub unsafe extern "C" fn retro_load_game(info: *const GameInfo) -> bool {
    guard(false, || {
        let Some(info) = (unsafe { info.as_ref() }) else {
            return fail(MISSING_CONTENT_PATH);
        };
        let Some(path) = game_path(info.path) else {
            return fail(MISSING_CONTENT_PATH);
        };
        // The frontend must accept the video format before any frame is
        // produced; declaring it up front also keeps it intact when content
        // turns out to be unreadable.
        let environment = core().callbacks.environment;
        if !configure_frontend(environment) {
            return fail("LavaX: this frontend does not support RGB565 video.");
        }
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(error) => {
                return fail(&format!("LavaX: failed to read the content file.\n{error}"));
            }
        };
        let mut emulator = match Emulator::load_content(&data) {
            Ok(emulator) => emulator,
            Err(error) => {
                return fail(&format!(
                    "LavaX: failed to load this program.\n{error}\n\nSupported content: .lav and .pac files."
                ));
            }
        };

        if let Err(error) = import_companion_files(&path, emulator.files_mut()) {
            log::warn!("failed to import companion files: {error}");
        }

        if !data.starts_with(b"PAC ") {
            import_packaged_resources(&path, &mut emulator);
        }

        let mut core = core();
        core.video.clear();
        core.emulator = Some(emulator);
        let environment = core.callbacks.environment;
        if let Some(emulator) = core.emulator.as_mut() {
            emulator.set_display_theme(read_theme_option(environment));
        }
        true
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_load_game_special(
    _game_type: u32,
    _info: *const GameInfo,
    _num_info: usize,
) -> bool {
    guard(false, || false)
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_unload_game() {
    guard((), || {
        let mut core = core();
        core.emulator = None;
        core.video.clear();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_run() {
    guard((), || {
        let mut core = core();
        if let Some(callback) = core.callbacks.input_poll {
            unsafe { callback() };
        }
        let input_state = core.callbacks.input_state;
        let mut keys = read_joypad(input_state);
        keys.extend(read_keyboard(input_state));

        if core.emulator.is_none() {
            return;
        }
        let environment = core.callbacks.environment;
        if core_options_updated(environment)
            && let Some(emulator) = core.emulator.as_mut()
        {
            emulator.set_display_theme(read_theme_option(environment));
        }
        let mut video = std::mem::take(&mut core.video);
        let emulator = core.emulator.as_mut().expect("emulator was checked");
        emulator.input_mut().set_keys(keys);
        let pointer = read_pointer(
            input_state,
            emulator.display().width(),
            emulator.display().height(),
        );
        emulator.input_mut().set_pointer(pointer);
        if let Err(error) = emulator.run_frame() {
            log::error!("frame execution failed: {error}");
        }

        let width = u32::from(emulator.display().width());
        let height = u32::from(emulator.display().height());
        let pixels = usize::try_from(width * height).expect("display dimensions fit usize");
        if video.len() != pixels {
            video.resize(pixels, 0);
        }
        emulator.display().to_rgb565(&mut video);
        core.video = video;

        if let Some(callback) = core.callbacks.video_refresh {
            unsafe {
                callback(
                    core.video.as_ptr().cast(),
                    width,
                    height,
                    width as usize * size_of::<u16>(),
                )
            };
        }
        emit_silence(&core.callbacks);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_reset() {
    guard((), || {
        if let Some(emulator) = core().emulator.as_mut() {
            emulator.reset();
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_serialize_size() -> usize {
    guard(0, || {
        if core().emulator.is_some() {
            SERIALIZED_STATE_CAPACITY
        } else {
            0
        }
    })
}

fn write_save_state_header(buffer: &mut [u8]) {
    buffer[..SAVE_STATE_MAGIC.len()].copy_from_slice(&SAVE_STATE_MAGIC);
    buffer[SAVE_STATE_MAGIC.len()..SAVE_STATE_HEADER_LEN]
        .copy_from_slice(&SAVE_STATE_FORMAT.to_le_bytes());
}

/// Returns the payload when the envelope matches this build's format.
fn read_save_state_payload(data: &[u8]) -> Option<&[u8]> {
    if data.len() < SAVE_STATE_HEADER_LEN || data[..SAVE_STATE_MAGIC.len()] != SAVE_STATE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(
        data[SAVE_STATE_MAGIC.len()..SAVE_STATE_HEADER_LEN]
            .try_into()
            .ok()?,
    );
    (version == SAVE_STATE_FORMAT).then(|| &data[SAVE_STATE_HEADER_LEN..])
}

#[unsafe(no_mangle)]
/// # Safety
/// `data` must point to at least `size` writable bytes.
pub unsafe extern "C" fn retro_serialize(data: *mut c_void, size: usize) -> bool {
    guard(false, || {
        if data.is_null() || size < SERIALIZED_STATE_CAPACITY {
            return false;
        }
        let core = core();
        let Some(emulator) = core.emulator.as_ref() else {
            return false;
        };
        let state = match emulator.save_state() {
            Ok(state) => state,
            Err(error) => {
                log::error!("failed to serialize state: {error}");
                return false;
            }
        };
        if state.len() > size - SAVE_STATE_HEADER_LEN {
            return false;
        }
        let output = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), size) };
        output.fill(0);
        write_save_state_header(output);
        output[SAVE_STATE_HEADER_LEN..SAVE_STATE_HEADER_LEN + state.len()].copy_from_slice(&state);
        true
    })
}

#[unsafe(no_mangle)]
/// # Safety
/// `data` must point to at least `size` readable bytes.
pub unsafe extern "C" fn retro_unserialize(data: *const c_void, size: usize) -> bool {
    guard(false, || {
        if data.is_null() || size < SAVE_STATE_HEADER_LEN {
            return false;
        }
        let input = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
        let Some(payload) = read_save_state_payload(input) else {
            log::warn!("rejecting save state with an unknown magic or format version");
            return false;
        };
        let mut core = core();
        let Some(emulator) = core.emulator.as_mut() else {
            return false;
        };
        match emulator.load_state(payload) {
            Ok(()) => true,
            Err(error) => {
                log::error!("failed to restore state: {error}");
                false
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_cheat_reset() {
    guard((), || {});
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_cheat_set(_index: u32, _enabled: bool, _code: *const c_char) {
    guard((), || {});
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_get_memory_data(id: u32) -> *mut c_void {
    guard(ptr::null_mut(), || {
        if id != MEMORY_SYSTEM_RAM {
            return ptr::null_mut();
        }
        core()
            .emulator
            .as_mut()
            .map_or(ptr::null_mut(), |emulator| {
                emulator.vm_mut().memory_mut().as_mut_ptr().cast()
            })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn retro_get_memory_size(id: u32) -> usize {
    guard(0, || {
        if id != MEMORY_SYSTEM_RAM {
            return 0;
        }
        core()
            .emulator
            .as_ref()
            .map_or(0, |emulator| emulator.vm().memory().len())
    })
}

const MISSING_CONTENT_PATH: &str =
    "The frontend passed no content path; this core loads content from a file path only.";

/// Report a load failure to both the log and the frontend's on-screen message.
fn fail(message: &str) -> bool {
    log::error!("{message}");
    let Ok(c_message) = CString::new(message) else {
        return false;
    };
    let mut message = Message {
        msg: c_message.as_ptr(),
        frames: 300,
    };
    call_environment(
        core().callbacks.environment,
        ENVIRONMENT_SET_MESSAGE,
        ptr::from_mut(&mut message).cast(),
    );
    false
}

fn configure_frontend(environment: EnvironmentCallback) -> bool {
    let mut pixel_format = PIXEL_FORMAT_RGB565;
    if !call_environment(
        environment,
        ENVIRONMENT_SET_PIXEL_FORMAT,
        ptr::from_mut(&mut pixel_format).cast(),
    ) {
        return false;
    }

    let mut performance_level = 1_u32;
    call_environment(
        environment,
        ENVIRONMENT_SET_PERFORMANCE_LEVEL,
        ptr::from_mut(&mut performance_level).cast(),
    );
    register_input_descriptors(environment);
    register_core_options(environment);
    true
}

const THEME_KEY: &CStr = c"lavaxemu_theme";
const THEME_DESC: &CStr = c"Monochrome color scheme";
const THEME_INFO: &CStr = c"Color scheme for monochrome programs. Classic reproduces the green LCD of the original console; White shows black text on a white background.";
const THEME_DEFAULT: &CStr = c"classic";

/// Value list shared by the v1 and v2 option definitions: two entries plus
/// the null terminator slots the interface requires.
static THEME_VALUES: [CoreOptionValue; CORE_OPTION_VALUES_MAX] = {
    let mut values = [CoreOptionValue {
        value: ptr::null(),
        label: ptr::null(),
    }; CORE_OPTION_VALUES_MAX];
    values[0] = CoreOptionValue {
        value: c"classic".as_ptr(),
        label: c"Classic (green LCD)".as_ptr(),
    };
    values[1] = CoreOptionValue {
        value: c"white".as_ptr(),
        label: c"White (black text)".as_ptr(),
    };
    values
};

const EMPTY_OPTION_VALUE: CoreOptionValue = CoreOptionValue {
    value: ptr::null(),
    label: ptr::null(),
};

const EMPTY_DEFINITION_V1: CoreOptionDefinition = CoreOptionDefinition {
    key: ptr::null(),
    desc: ptr::null(),
    info: ptr::null(),
    values: [EMPTY_OPTION_VALUE; CORE_OPTION_VALUES_MAX],
    default_value: ptr::null(),
};

const EMPTY_DEFINITION_V2: CoreOptionV2Definition = CoreOptionV2Definition {
    key: ptr::null(),
    desc: ptr::null(),
    desc_categorized: ptr::null(),
    info: ptr::null(),
    info_categorized: ptr::null(),
    category_key: ptr::null(),
    values: [EMPTY_OPTION_VALUE; CORE_OPTION_VALUES_MAX],
    default_value: ptr::null(),
};

const THEME_DEFINITION_V1: CoreOptionDefinition = CoreOptionDefinition {
    key: THEME_KEY.as_ptr(),
    desc: THEME_DESC.as_ptr(),
    info: THEME_INFO.as_ptr(),
    values: THEME_VALUES,
    default_value: THEME_DEFAULT.as_ptr(),
};

const THEME_DEFINITION_V2: CoreOptionV2Definition = CoreOptionV2Definition {
    key: THEME_KEY.as_ptr(),
    desc: THEME_DESC.as_ptr(),
    desc_categorized: ptr::null(),
    info: THEME_INFO.as_ptr(),
    info_categorized: ptr::null(),
    category_key: ptr::null(),
    values: THEME_VALUES,
    default_value: THEME_DEFAULT.as_ptr(),
};

static CORE_OPTIONS_V1: [CoreOptionDefinition; 2] = [THEME_DEFINITION_V1, EMPTY_DEFINITION_V1];

static THEME_DEFINITIONS_V2: [CoreOptionV2Definition; 2] =
    [THEME_DEFINITION_V2, EMPTY_DEFINITION_V2];

static CORE_OPTIONS_V2: CoreOptionsV2 = CoreOptionsV2 {
    categories: ptr::null(),
    definitions: THEME_DEFINITIONS_V2.as_ptr(),
};

/// Publish the display-theme core option, preferring the v2 interface and
/// falling back to v1 so older frontends still see the setting.
fn register_core_options(environment: EnvironmentCallback) {
    if call_environment(
        environment,
        ENVIRONMENT_SET_CORE_OPTIONS_V2,
        ptr::from_ref(&CORE_OPTIONS_V2).cast_mut().cast(),
    ) {
        return;
    }
    call_environment(
        environment,
        ENVIRONMENT_SET_CORE_OPTIONS,
        CORE_OPTIONS_V1.as_ptr().cast_mut().cast(),
    );
}

/// True when the frontend reports that a core option value changed.
fn core_options_updated(environment: EnvironmentCallback) -> bool {
    let mut updated = false;
    call_environment(
        environment,
        ENVIRONMENT_GET_VARIABLE_UPDATE,
        ptr::from_mut(&mut updated).cast(),
    ) && updated
}

/// Read the display theme from the frontend's core option store, defaulting
/// to the classic look when the variable is missing or unknown.
fn read_theme_option(environment: EnvironmentCallback) -> DisplayTheme {
    let mut variable = Variable {
        key: THEME_KEY.as_ptr(),
        value: ptr::null(),
    };
    if call_environment(
        environment,
        ENVIRONMENT_GET_VARIABLE,
        ptr::from_mut(&mut variable).cast(),
    ) && !variable.value.is_null()
        && unsafe { CStr::from_ptr(variable.value) } == c"white"
    {
        return DisplayTheme::White;
    }
    DisplayTheme::Classic
}

fn register_input_descriptors(environment: EnvironmentCallback) {
    let descriptors = [
        descriptor(JOYPAD_UP, c"Up"),
        descriptor(JOYPAD_DOWN, c"Down"),
        descriptor(JOYPAD_LEFT, c"Left"),
        descriptor(JOYPAD_RIGHT, c"Right"),
        descriptor(JOYPAD_A, c"B"),
        descriptor(JOYPAD_B, c"N"),
        descriptor(JOYPAD_X, c"M"),
        descriptor(JOYPAD_Y, c"G"),
        descriptor(JOYPAD_SELECT, c"H"),
        descriptor(JOYPAD_START, c"J"),
        descriptor(JOYPAD_L, c"Page Up"),
        descriptor(JOYPAD_R, c"Page Down"),
        InputDescriptor {
            port: 0,
            device: DEVICE_POINTER,
            index: 0,
            id: POINTER_PRESSED,
            description: c"Pointer".as_ptr(),
        },
        InputDescriptor {
            port: 0,
            device: 0,
            index: 0,
            id: 0,
            description: ptr::null(),
        },
    ];
    call_environment(
        environment,
        ENVIRONMENT_SET_INPUT_DESCRIPTORS,
        descriptors.as_ptr().cast_mut().cast(),
    );
}

fn descriptor(id: u32, description: &'static CStr) -> InputDescriptor {
    InputDescriptor {
        port: 0,
        device: DEVICE_JOYPAD,
        index: 0,
        id,
        description: description.as_ptr(),
    }
}

fn call_environment(callback: EnvironmentCallback, command: u32, data: *mut c_void) -> bool {
    callback.is_some_and(|callback| unsafe { callback(command, data) })
}

fn read_joypad(callback: InputStateCallback) -> Vec<u8> {
    let mappings = [
        (JOYPAD_UP, 20),
        (JOYPAD_DOWN, 21),
        (JOYPAD_RIGHT, 22),
        (JOYPAD_LEFT, 23),
        (JOYPAD_A, b'b'),
        (JOYPAD_B, b'n'),
        (JOYPAD_X, b'm'),
        (JOYPAD_Y, b'g'),
        (JOYPAD_SELECT, b'h'),
        (JOYPAD_START, b'j'),
        (JOYPAD_L, 19),
        (JOYPAD_R, 14),
    ];
    mappings
        .into_iter()
        .filter_map(|(id, key)| {
            let pressed =
                callback.is_some_and(|callback| unsafe { callback(0, DEVICE_JOYPAD, 0, id) != 0 });
            pressed.then_some(key)
        })
        .collect()
}

fn read_keyboard(callback: InputStateCallback) -> Vec<u8> {
    let Some(callback) = callback else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    let mut poll = |physical, guest| {
        if unsafe { callback(0, DEVICE_KEYBOARD, 0, physical) } != 0 {
            keys.push(guest);
        }
    };
    for letter in b'a'..=b'z' {
        poll(u32::from(letter), letter);
    }
    for (index, guest) in b"bnmghjtyu".iter().copied().enumerate() {
        poll(u32::from(b'1') + index as u32, guest);
    }
    // Physical IDs follow retro_key in libretro.h, not platform virtual keys.
    for (physical, guest) in [
        (8, 14),
        (9, 19),
        (13, 13),
        (27, 27),
        (32, b' '),
        (46, b'.'),
        (48, b'0'),
        (273, 20),
        (274, 21),
        (275, 22),
        (276, 23),
        (280, 19),
        (281, 14),
        (282, 28),
        (283, 29),
        (284, 30),
        (285, 31),
        (258, 15),
        (260, 39),
        (262, 38),
        (264, 37),
        (286, 25),
        (287, 18),
        (303, 26),
        (304, 26),
    ] {
        poll(physical, guest);
    }
    keys
}

fn read_pointer(callback: InputStateCallback, width: u16, height: u16) -> Option<PointerState> {
    let callback = callback?;
    let pressed = unsafe { callback(0, DEVICE_POINTER, 0, POINTER_PRESSED) != 0 };
    let raw_x = unsafe { callback(0, DEVICE_POINTER, 0, POINTER_X) };
    let raw_y = unsafe { callback(0, DEVICE_POINTER, 0, POINTER_Y) };
    if !pressed && raw_x == 0 && raw_y == 0 {
        return None;
    }

    let scale = |value: i16, extent: u16| {
        let normalized = i32::from(value) + 32_768;
        (normalized * i32::from(extent) / 65_536).clamp(0, i32::from(extent.saturating_sub(1)))
            as i16
    };
    Some(PointerState {
        x: scale(raw_x, width),
        y: scale(raw_y, height),
        pressed,
    })
}

fn emit_silence(callbacks: &Callbacks) {
    static SILENCE: [i16; AUDIO_FRAMES_PER_VIDEO_FRAME * 2] = [0; AUDIO_FRAMES_PER_VIDEO_FRAME * 2];
    if let Some(callback) = callbacks.audio_sample_batch {
        unsafe { callback(SILENCE.as_ptr(), AUDIO_FRAMES_PER_VIDEO_FRAME) };
    }
}

fn game_path(path: *const c_char) -> Option<PathBuf> {
    if path.is_null() {
        return None;
    }
    let path = unsafe { CStr::from_ptr(path) };
    if path.is_empty() {
        return None;
    }
    let path = PathBuf::from(path.to_string_lossy().as_ref());
    // Device paths such as "sdmc:/switch/game.lav" are already absolute for
    // the host filesystem layer; std::path::absolute would prepend the
    // working directory and hide the device prefix.
    if has_device_prefix(&path) {
        return Some(path);
    }
    std::path::absolute(path).ok()
}

fn has_device_prefix(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Normal(name))
            if name
                .to_str()
                .is_some_and(|name| name.len() > 1 && name.ends_with(':'))
    )
}

fn import_companion_files(
    program_path: &Path,
    files: &mut lavaxemu_core::VirtualFileSystem,
) -> std::io::Result<()> {
    let parent = program_path.parent().unwrap_or_else(|| Path::new("."));
    let root = parent
        .ancestors()
        .take(4)
        .find(|ancestor| {
            let device_folder = program_path
                .strip_prefix(ancestor)
                .ok()
                .and_then(|relative| relative.components().next());
            if !device_folder.is_some_and(|folder| {
                folder.as_os_str().eq_ignore_ascii_case("GVmaker")
                    || folder.as_os_str().eq_ignore_ascii_case("LAVA")
                    || folder.as_os_str().eq_ignore_ascii_case("LAVA2")
            }) {
                return false;
            }
            fs::read_dir(ancestor).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry.file_type().is_ok_and(|kind| kind.is_dir())
                        && entry.file_name().eq_ignore_ascii_case("LavaData")
                })
            })
        })
        .unwrap_or(parent);
    // EmulatorJS unpacks a flat ZIP archive into the wasm filesystem root,
    // which also holds its own virtual directories (/dev, /proc, /usr). Only
    // import the files sitting directly in the root in that case.
    let recurse = !(cfg!(target_os = "emscripten") && root == Path::new("/"));
    import_directory(root, root, program_path, files, recurse)
}

fn import_packaged_resources(program_path: &Path, emulator: &mut Emulator) {
    let parent = program_path.parent().unwrap_or_else(|| Path::new("."));
    for directory in parent.ancestors().take(2) {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        let mut packages: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pac"))
            })
            .collect();
        packages.sort();
        for path in packages {
            let Ok(data) = fs::read(&path) else { continue };
            match emulator.import_matching_package(&data) {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => log::debug!("ignored companion package {}: {error}", path.display()),
            }
        }
    }
}

fn import_directory(
    root: &Path,
    directory: &Path,
    program_path: &Path,
    files: &mut lavaxemu_core::VirtualFileSystem,
    recurse: bool,
) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if recurse {
                import_directory(root, &path, program_path, files, recurse)?;
            }
        } else if file_type.is_file() && path != program_path {
            let relative = path
                .strip_prefix(root)
                .expect("entry must be below content root");
            let virtual_path = format!("/{}", relative.to_string_lossy().replace('\\', "/"));
            files.import_file(&virtual_path, fs::read(path)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    static VIDEO_WIDTH: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn environment(command: u32, data: *mut c_void) -> bool {
        // Answer the theme variable so the load path exercises the option
        // plumbing end to end.
        if command == ENVIRONMENT_GET_VARIABLE {
            let variable = unsafe { data.cast::<Variable>().as_mut().unwrap() };
            variable.value = c"white".as_ptr();
            return true;
        }
        command == ENVIRONMENT_SET_PIXEL_FORMAT
            || command == ENVIRONMENT_SET_INPUT_DESCRIPTORS
            || command == ENVIRONMENT_SET_PERFORMANCE_LEVEL
            || command == ENVIRONMENT_SET_CORE_OPTIONS_V2
            || command == ENVIRONMENT_GET_VARIABLE_UPDATE
    }

    unsafe extern "C" fn video(_data: *const c_void, width: u32, _height: u32, _pitch: usize) {
        VIDEO_WIDTH.store(width, Ordering::Relaxed);
    }

    unsafe extern "C" fn space_key(_port: u32, device: u32, _index: u32, id: u32) -> i16 {
        i16::from(device == DEVICE_KEYBOARD && id == 32)
    }

    #[test]
    fn loads_runs_and_serializes_content() {
        let mut image = [0_u8; 17];
        image[..4].copy_from_slice(b"LAV\x12");
        image[9] = 10;
        image[10] = 5;
        image[16] = 4;
        // Keep the program in its own directory: companion-file import walks
        // the content directory, so a shared temp root would be far too big.
        let directory =
            std::env::temp_dir().join(format!("lavaxemu-libretro-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("game.lav");
        fs::write(&path, image).unwrap();
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let info = GameInfo {
            path: path.as_ptr(),
            data: ptr::null(),
            size: 0,
            meta: ptr::null(),
        };

        retro_set_environment(Some(environment));
        retro_set_video_refresh(Some(video));
        assert!(unsafe { retro_load_game(&info) });
        retro_run();
        assert_eq!(VIDEO_WIDTH.load(Ordering::Relaxed), 160);
        assert_eq!(retro_get_memory_size(MEMORY_SYSTEM_RAM), 0x0100_0000);

        let mut state = vec![0_u8; retro_serialize_size()];
        assert!(unsafe { retro_serialize(state.as_mut_ptr().cast(), state.len()) });
        assert_eq!(&state[..SAVE_STATE_MAGIC.len()], &SAVE_STATE_MAGIC);
        assert_eq!(
            u32::from_le_bytes(
                state[SAVE_STATE_MAGIC.len()..SAVE_STATE_HEADER_LEN]
                    .try_into()
                    .unwrap()
            ),
            SAVE_STATE_FORMAT
        );
        assert!(unsafe { retro_unserialize(state.as_ptr().cast(), state.len()) });
        retro_unload_game();
        let mut package = vec![0; 18];
        package[..4].copy_from_slice(b"PAC ");
        package[16..18].copy_from_slice(&1u16.to_le_bytes());
        let mut header = [0; 64];
        header[..4].copy_from_slice(&(image.len() as u32).to_le_bytes());
        header[4..17].copy_from_slice(b"LAVA/test.lav");
        package.extend_from_slice(&header);
        package.extend_from_slice(&image);
        let package_path = directory.join("game.pac");
        fs::write(&package_path, &package).unwrap();
        let package_path = std::ffi::CString::new(package_path.to_str().unwrap()).unwrap();
        let info = GameInfo {
            path: package_path.as_ptr(),
            data: ptr::null(),
            size: 0,
            meta: ptr::null(),
        };
        assert!(unsafe { retro_load_game(&info) });
        retro_run();
        assert_eq!(VIDEO_WIDTH.load(Ordering::Relaxed), 160);
        retro_unload_game();

        let mut keyboard_image = image[..16].to_vec();
        keyboard_image.extend_from_slice(&[0x81, 0x38, 0x40]);
        let keyboard_path = directory.join("keyboard.lav");
        fs::write(&keyboard_path, &keyboard_image).unwrap();
        let keyboard_path = std::ffi::CString::new(keyboard_path.to_str().unwrap()).unwrap();
        let info = GameInfo {
            path: keyboard_path.as_ptr(),
            data: ptr::null(),
            size: 0,
            meta: ptr::null(),
        };
        assert!(unsafe { retro_load_game(&info) });
        retro_set_input_state(Some(space_key));
        retro_run();
        assert_eq!(core().emulator.as_ref().unwrap().vm().result(), 32);
        retro_set_input_state(None);
        retro_unload_game();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn save_state_envelope_rejects_other_versions() {
        let mut buffer = vec![0_u8; SAVE_STATE_HEADER_LEN + 3];
        buffer[SAVE_STATE_HEADER_LEN..].copy_from_slice(&[1, 2, 3]);
        write_save_state_header(&mut buffer);
        assert_eq!(
            read_save_state_payload(&buffer),
            Some(&[1_u8, 2, 3][..]),
            "a freshly written envelope must be accepted"
        );

        buffer[SAVE_STATE_MAGIC.len()] = 0xFF;
        assert_eq!(
            read_save_state_payload(&buffer),
            None,
            "a state from another format version must be rejected"
        );
    }

    #[test]
    fn catches_panics_at_the_abi_boundary() {
        assert_eq!(guard(7, || panic!("boom")), 7);
    }

    #[test]
    fn rejects_content_without_a_path() {
        let image = [0_u8; 17];
        let info = GameInfo {
            path: ptr::null(),
            data: image.as_ptr().cast(),
            size: image.len(),
            meta: ptr::null(),
        };
        assert!(!unsafe { retro_load_game(&info) });
    }

    #[test]
    fn keeps_device_prefixed_content_paths_as_written() {
        for raw in ["sdmc:/switch/lavax/game.lav", "ums:/game.lav"] {
            let path = CString::new(raw).unwrap();
            assert_eq!(game_path(path.as_ptr()), Some(PathBuf::from(raw)));
        }

        let relative = CString::new("game.lav").unwrap();
        let resolved = game_path(relative.as_ptr()).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("game.lav"));

        assert!(!has_device_prefix(Path::new("/switch/lavax/game.lav")));
        assert!(!has_device_prefix(Path::new("switch/game.lav")));
        assert!(!has_device_prefix(Path::new("game.lav")));
        #[cfg(windows)]
        assert!(!has_device_prefix(Path::new("C:game.lav")));
    }

    #[test]
    fn polls_keyboard_letters_confirmation_help_and_number_aliases() {
        unsafe extern "C" fn keyboard(_port: u32, device: u32, _index: u32, id: u32) -> i16 {
            i16::from(device == DEVICE_KEYBOARD && matches!(id, 13 | 49 | 103 | 273 | 286 | 304))
        }
        let mut keys = read_keyboard(Some(keyboard));
        keys.sort_unstable();
        assert_eq!(keys, [13, 20, 25, 26, b'b', b'g']);
    }

    #[test]
    fn finds_matching_packages_beside_the_unpacked_directory() {
        let root = tempfile::tempdir().unwrap();
        let unpacked = root.path().join("unpacked");
        fs::create_dir(&unpacked).unwrap();
        let image = b"LAV\x12\0\0\0\0\0\0\0\0\0\0\0\0\x40";
        let path = unpacked.join("test.lav");
        fs::write(&path, image).unwrap();
        let mut package = vec![0; 18];
        package[..4].copy_from_slice(b"PAC ");
        package[16..18].copy_from_slice(&2u16.to_le_bytes());
        for (name, bytes) in [
            ("LAVA/test.lav", image.as_slice()),
            ("LavaData/data.dat", &[7][..]),
        ] {
            let mut header = [0; 64];
            header[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            header[4..4 + name.len()].copy_from_slice(name.as_bytes());
            package.extend_from_slice(&header);
            package.extend_from_slice(bytes);
        }
        fs::write(root.path().join("test.pac"), package).unwrap();
        let mut emulator = Emulator::load_content(image).unwrap();
        import_packaged_resources(&path, &mut emulator);
        assert_eq!(emulator.files().file("/LavaData/data.dat"), Some(&[7][..]));
    }

    static V2_ACCEPTED: AtomicBool = AtomicBool::new(false);
    static V1_ACCEPTED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn accepts_v2_options(command: u32, _data: *mut c_void) -> bool {
        if command == ENVIRONMENT_SET_CORE_OPTIONS_V2 {
            V2_ACCEPTED.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    unsafe extern "C" fn accepts_v1_options(command: u32, _data: *mut c_void) -> bool {
        if command == ENVIRONMENT_SET_CORE_OPTIONS {
            V1_ACCEPTED.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    #[test]
    fn registers_core_options_with_v2_and_v1_fallback() {
        V2_ACCEPTED.store(false, Ordering::Relaxed);
        V1_ACCEPTED.store(false, Ordering::Relaxed);
        register_core_options(Some(accepts_v2_options));
        assert!(V2_ACCEPTED.load(Ordering::Relaxed));
        assert!(!V1_ACCEPTED.load(Ordering::Relaxed));

        V2_ACCEPTED.store(false, Ordering::Relaxed);
        V1_ACCEPTED.store(false, Ordering::Relaxed);
        register_core_options(Some(accepts_v1_options));
        assert!(!V2_ACCEPTED.load(Ordering::Relaxed));
        assert!(V1_ACCEPTED.load(Ordering::Relaxed));
    }

    #[test]
    fn reads_the_theme_from_frontend_variables() {
        unsafe extern "C" fn white(command: u32, data: *mut c_void) -> bool {
            if command == ENVIRONMENT_GET_VARIABLE {
                let variable = unsafe { data.cast::<Variable>().as_mut().unwrap() };
                variable.value = c"white".as_ptr();
                return true;
            }
            false
        }
        unsafe extern "C" fn unknown_value(command: u32, data: *mut c_void) -> bool {
            if command == ENVIRONMENT_GET_VARIABLE {
                let variable = unsafe { data.cast::<Variable>().as_mut().unwrap() };
                variable.value = c"amber".as_ptr();
                return true;
            }
            false
        }
        unsafe extern "C" fn missing_value(command: u32, data: *mut c_void) -> bool {
            if command == ENVIRONMENT_GET_VARIABLE {
                let variable = unsafe { data.cast::<Variable>().as_mut().unwrap() };
                variable.value = ptr::null();
                return true;
            }
            false
        }

        assert_eq!(read_theme_option(Some(white)), DisplayTheme::White);
        assert_eq!(
            read_theme_option(Some(unknown_value)),
            DisplayTheme::Classic
        );
        assert_eq!(
            read_theme_option(Some(missing_value)),
            DisplayTheme::Classic
        );
        assert_eq!(read_theme_option(None), DisplayTheme::Classic);
    }
}
