//! GUI launcher used when `lavaxemu` is started without command-line arguments.
//!
//! Any argument (including `--help`, `--version`, a game path, or a headless
//! flag) keeps the existing CLI path untouched. Only the bare executable opens
//! the shared [`emu_shell`] window, which spawns this same executable with
//! explicit CLI arguments.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use emu_shell::{ArgCategory, ArgSpec, FirmwareState, LaunchRequest, LauncherSpec, SystemDirMode};

/// Open the launcher window.
pub fn run() -> anyhow::Result<()> {
    emu_shell::run(launcher_spec()).map_err(anyhow::Error::msg)
}

fn launcher_spec() -> LauncherSpec {
    LauncherSpec {
        app_id: "lavaxemu",
        window_title: "LavaXEmu 启动器".to_string(),
        heading: "LavaXEmu 启动器".to_string(),
        intro: "选择游戏程序后启动。命令行用法保持不变：lavaxemu --help。".to_string(),
        models: Vec::new(),
        default_model: None,
        system_dir_mode: SystemDirMode::Hidden,
        default_system_dir: PathBuf::new(),
        system_dir_label: "系统目录".to_string(),
        firmware_hint: String::new(),
        game_label: "游戏程序 (.lav)".to_string(),
        game_extensions: vec!["lav".to_string(), "pac".to_string()],
        allow_launch_without_game: false,
        game_accepts_directory: false,
        args: cli_arg_specs(),
        firmware_check: firmware_state,
        build_args,
    }
}

struct ArgMeta {
    help: &'static str,
    value_hint: Option<&'static str>,
    category: ArgCategory,
}

fn arg_meta(long: &str) -> Option<ArgMeta> {
    let (help, value_hint, category) = match long {
        "info" => ("解析程序并打印元数据，不运行", None, ArgCategory::Batch),
        "headless" => ("不打开窗口运行", None, ArgCategory::Batch),
        "frames" => ("无窗口模式运行的帧数", Some("帧数"), ArgCategory::Batch),
        "screenshot" => (
            "将最后一帧保存为 PNG 文件",
            Some("PNG 路径"),
            ArgCategory::Batch,
        ),
        "scale" => (
            "窗口初始整数缩放倍数（1–8）",
            Some("1–8"),
            ArgCategory::Interactive,
        ),
        "theme" => (
            "单色显示配色（classic 或 white）",
            Some("classic|white"),
            ArgCategory::Interactive,
        ),
        "read-only" => ("不将虚拟文件改动写回磁盘", None, ArgCategory::Interactive),
        _ => return None,
    };
    Some(ArgMeta {
        help,
        value_hint,
        category,
    })
}

/// Build the launcher's option list from the real CLI definition so the
/// picker, autocomplete and validation never drift from `lavaxemu --help`.
fn cli_arg_specs() -> Vec<ArgSpec> {
    let command = crate::standalone::cli::Cli::command();
    let mut specs = Vec::new();
    for arg in command.get_arguments() {
        let id = arg.get_id().as_str();
        if arg.is_positional() || arg.is_hide_set() || matches!(id, "help" | "version") {
            continue;
        }
        let Some(long) = arg.get_long() else {
            continue;
        };
        let meta = arg_meta(long);
        let takes_value = arg.get_action().takes_values();
        let category = meta
            .as_ref()
            .map(|meta| meta.category)
            .unwrap_or(ArgCategory::Interactive);
        let value_name = if takes_value {
            Some(
                meta.as_ref()
                    .and_then(|meta| meta.value_hint)
                    .map(str::to_string)
                    .or_else(|| {
                        arg.get_value_names()
                            .and_then(|names| names.first())
                            .map(|name| name.to_string())
                    })
                    .unwrap_or_else(|| id.to_ascii_uppercase()),
            )
        } else {
            None
        };
        let choices = arg
            .get_possible_values()
            .into_iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| value.get_name().to_string())
            .collect();
        let default = arg
            .get_default_values()
            .first()
            .map(|value| value.to_string_lossy().into_owned())
            .filter(|value| !value.is_empty());
        let help = meta
            .as_ref()
            .map(|meta| meta.help.to_string())
            .or_else(|| arg.get_help().map(|help| help.to_string()))
            .unwrap_or_default();
        let multiple = matches!(
            arg.get_action(),
            clap::ArgAction::Append | clap::ArgAction::Count
        );
        specs.push(ArgSpec {
            long: long.to_string(),
            short: arg.get_short(),
            takes_value,
            value_name,
            choices,
            default,
            multiple,
            help,
            category,
        });
    }
    specs
}

fn firmware_state(_model_id: &str, _system_dir: &Path) -> FirmwareState {
    FirmwareState::NotRequired
}

fn build_args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(game) = &request.game_file {
        args.push(game.as_os_str().to_os_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_passes_program_positionally() {
        let request = LaunchRequest {
            model: None,
            system_dir: PathBuf::new(),
            game_file: Some(PathBuf::from("D:/games/demo.lav")),
            firmware_only: false,
        };
        assert_eq!(
            build_args(&request),
            vec![OsString::from("D:/games/demo.lav")]
        );
    }

    #[test]
    fn arg_specs_cover_every_cli_option() {
        let specs = cli_arg_specs();
        let mut cli_longs: Vec<String> = crate::standalone::cli::Cli::command()
            .get_arguments()
            .filter(|arg| !arg.is_positional() && !arg.is_hide_set())
            .filter_map(|arg| arg.get_long().map(str::to_string))
            .filter(|long| long != "help" && long != "version")
            .collect();
        cli_longs.sort();
        let mut spec_longs: Vec<String> = specs.iter().map(|spec| spec.long.clone()).collect();
        spec_longs.sort();
        assert_eq!(spec_longs, cli_longs);

        let info = specs
            .iter()
            .find(|spec| spec.long == "info")
            .expect("--info missing");
        assert_eq!(info.category, ArgCategory::Batch);

        let headless = specs
            .iter()
            .find(|spec| spec.long == "headless")
            .expect("--headless missing");
        assert_eq!(headless.category, ArgCategory::Batch);

        let frames = specs
            .iter()
            .find(|spec| spec.long == "frames")
            .expect("--frames missing");
        assert_eq!(frames.category, ArgCategory::Batch);
        assert_eq!(frames.default.as_deref(), Some("600"));

        let screenshot = specs
            .iter()
            .find(|spec| spec.long == "screenshot")
            .expect("--screenshot missing");
        assert_eq!(screenshot.category, ArgCategory::Batch);
        assert!(screenshot.takes_value);
        assert!(screenshot.help.contains("PNG"), "{}", screenshot.help);

        let scale = specs
            .iter()
            .find(|spec| spec.long == "scale")
            .expect("--scale missing");
        assert_eq!(scale.category, ArgCategory::Interactive);
        assert_eq!(scale.default.as_deref(), Some("3"));
        assert_eq!(scale.value_name.as_deref(), Some("1–8"));

        let theme = specs
            .iter()
            .find(|spec| spec.long == "theme")
            .expect("--theme missing");
        assert_eq!(theme.category, ArgCategory::Interactive);
        assert_eq!(theme.default.as_deref(), Some("classic"));
        assert!(theme.help.contains("classic"), "{}", theme.help);

        let read_only = specs
            .iter()
            .find(|spec| spec.long == "read-only")
            .expect("--read-only missing");
        assert!(!read_only.takes_value);
        assert_eq!(read_only.category, ArgCategory::Interactive);
    }

    #[test]
    fn launcher_spec_exposes_hidden_system_dir_and_empty_models() {
        let spec = launcher_spec();
        assert_eq!(spec.app_id, "lavaxemu");
        assert_eq!(spec.system_dir_mode, SystemDirMode::Hidden);
        assert!(spec.models.is_empty());
        assert_eq!(spec.default_model, None);
        assert!(spec.default_system_dir.as_os_str().is_empty());
        assert!(!spec.game_accepts_directory);
        assert!(!spec.allow_launch_without_game);
        assert_eq!(
            (spec.firmware_check)("anything", Path::new("missing")),
            FirmwareState::NotRequired
        );
        assert_eq!(
            firmware_state("anything", Path::new("missing")),
            FirmwareState::NotRequired
        );
    }
}
