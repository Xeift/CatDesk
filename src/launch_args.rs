use crate::state::{Mode, ToolMode};

pub(crate) const USAGE: &str = "\
Usage:
  catdesk
  catdesk --headless --mode <computer|browser|both> --access <read-write|read-only> [--local-only]
  catdesk --help

Headless mode requires explicit choices for --mode and --access. Without
--local-only, it requires an existing tunnel configuration. Use --local-only
with your own tunnel or proxy. Run it from the workspace or set WORKSPACE_ROOT.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    Interactive,
    BackgroundRouter {
        local_only: bool,
    },
    Help,
    Headless {
        mode: Mode,
        access: ToolMode,
        local_only: bool,
    },
}

pub(crate) fn parse(args: &[String]) -> Result<Launch, String> {
    let options = match args {
        [] => return Ok(Launch::Interactive),
        [flag] if flag == "--background-router" => {
            return Ok(Launch::BackgroundRouter { local_only: false });
        }
        [flag, option] if flag == "--background-router" && option == "--local-only" => {
            return Ok(Launch::BackgroundRouter { local_only: true });
        }
        [flag] if flag == "--help" => return Ok(Launch::Help),
        [flag, help] if flag == "--headless" && help == "--help" => return Ok(Launch::Help),
        [flag, options @ ..] if flag == "--headless" => options,
        [flag, ..] => return Err(format!("Unexpected argument: {flag}")),
    };

    let mut mode = None;
    let mut access = None;
    let mut local_only = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--mode" if mode.is_some() => return Err("--mode can only be specified once.".into()),
            "--mode" => {
                let value = options.next().ok_or("--mode requires a value.")?;
                mode = Some(match value.as_str() {
                    "computer" => Mode::Computer,
                    "browser" => Mode::Browser,
                    "both" => Mode::Both,
                    _ => {
                        return Err(format!(
                            "Invalid --mode: {value}. Choose computer, browser, or both."
                        ));
                    }
                });
            }
            "--access" if access.is_some() => {
                return Err("--access can only be specified once.".into());
            }
            "--access" => {
                let value = options.next().ok_or("--access requires a value.")?;
                access = Some(match value.as_str() {
                    "read-write" => ToolMode::MultiTools,
                    "read-only" => ToolMode::ReadOnly,
                    _ => {
                        return Err(format!(
                            "Invalid --access: {value}. Choose read-write or read-only."
                        ));
                    }
                });
            }
            "--local-only" if local_only => {
                return Err("--local-only can only be specified once.".into());
            }
            "--local-only" => local_only = true,
            _ => return Err(format!("Unexpected headless argument: {option}")),
        }
    }

    Ok(Launch::Headless {
        mode: mode.ok_or("Headless mode requires --mode.")?,
        access: access.ok_or("Headless mode requires --access.")?,
        local_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Launch, String> {
        parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn preserves_interactive_and_internal_router_entry_points() {
        assert_eq!(parse_args(&[]), Ok(Launch::Interactive));
        assert_eq!(
            parse_args(&["--background-router"]),
            Ok(Launch::BackgroundRouter { local_only: false })
        );
        assert_eq!(
            parse_args(&["--background-router", "--local-only"]),
            Ok(Launch::BackgroundRouter { local_only: true })
        );
        assert_eq!(parse_args(&["--help"]), Ok(Launch::Help));
        assert_eq!(parse_args(&["--headless", "--help"]), Ok(Launch::Help));
    }

    #[test]
    fn headless_reuses_the_interactive_mode_and_access_choices() {
        for (mode, expected_mode) in [
            ("computer", Mode::Computer),
            ("browser", Mode::Browser),
            ("both", Mode::Both),
        ] {
            for (access, expected_access) in [
                ("read-write", ToolMode::MultiTools),
                ("read-only", ToolMode::ReadOnly),
            ] {
                assert_eq!(
                    parse_args(&["--headless", "--access", access, "--mode", mode]),
                    Ok(Launch::Headless {
                        mode: expected_mode,
                        access: expected_access,
                        local_only: false,
                    }),
                );
            }
        }
    }

    #[test]
    fn local_only_is_an_explicit_headless_option() {
        assert_eq!(
            parse_args(&[
                "--headless",
                "--local-only",
                "--mode",
                "both",
                "--access",
                "read-only"
            ]),
            Ok(Launch::Headless {
                mode: Mode::Both,
                access: ToolMode::ReadOnly,
                local_only: true,
            })
        );
        assert!(parse_args(&["--local-only"]).is_err());
        assert!(parse_args(&["--headless", "--local-only"]).is_err());
        assert!(
            parse_args(&[
                "--headless",
                "--mode",
                "computer",
                "--access",
                "read-write",
                "--local-only",
                "--local-only",
            ])
            .is_err()
        );
    }

    #[test]
    fn headless_never_defaults_a_choice() {
        assert_eq!(
            parse_args(&["--headless", "--access", "read-write"]),
            Err("Headless mode requires --mode.".into()),
        );
        assert_eq!(
            parse_args(&["--headless", "--mode", "computer"]),
            Err("Headless mode requires --access.".into()),
        );
    }

    #[test]
    fn rejects_invalid_modes_permissions_and_unknown_flags() {
        for args in [
            vec!["--mode", "computer"],
            vec!["--headles"],
            vec!["--headless", "--mode", "remote", "--access", "read-only"],
            vec!["--headless", "--mode", "computer", "--access", "write-only"],
            vec!["--headless", "--mode", "computer", "--access"],
            vec![
                "--headless",
                "--mode",
                "computer",
                "--access",
                "read-only",
                "--auto",
            ],
            vec![
                "--headless",
                "--access",
                "read-only",
                "--access",
                "read-write",
            ],
            vec!["--headless", "--mode", "computer", "--mode", "both"],
        ] {
            assert!(parse_args(&args).is_err(), "{args:?}");
        }
    }
}
