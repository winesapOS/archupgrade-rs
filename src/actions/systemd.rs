use std::path::Path;

use tracing::{info, warn};

use crate::actions::shell::{CommandRunner, CommandSpec};
use crate::error::AppError;
use crate::spec::schema::{SystemdAction, SystemdOp};

#[must_use]
pub fn is_systemd_running() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

pub fn execute_systemd(
    runner: &dyn CommandRunner,
    root: &Path,
    action: &SystemdAction,
    systemd_running: bool,
) -> Result<(), AppError> {
    let live = systemd_running && root == Path::new("/");
    let invocations = build_systemctl_invocations(root, action, live);

    if invocations.is_empty() {
        info!(
            action = ?action.action,
            units = ?action.units,
            "skipping runtime-only systemd action outside live systemd root"
        );
        return Ok(());
    }

    for spec in invocations {
        let res = runner.run(&spec)?;
        if !res.success() {
            if action.ignore_missing {
                warn!(
                    args = ?spec.args,
                    exit_code = res.exit_code,
                    stderr = %res.stderr.trim(),
                    "systemctl failed but ignore_missing is enabled"
                );
            } else {
                return Err(AppError::CommandFailed {
                    program: format!("systemctl {}", spec.args.join(" ")),
                    exit_code: res.exit_code,
                    stderr: res.stderr.trim().to_owned(),
                });
            }
        }
    }

    Ok(())
}

fn build_systemctl_invocations(root: &Path, action: &SystemdAction, live: bool) -> Vec<CommandSpec> {
    let root_arg = (root != Path::new("/")).then(|| format!("--root={}", root.display()));
    let make = |base: &[&str], with_units: bool, allow_root: bool| -> CommandSpec {
        let mut args: Vec<String> = Vec::new();
        if allow_root {
            if let Some(ref r) = root_arg {
                args.push(r.clone());
            }
        }
        args.extend(base.iter().map(|s| (*s).to_owned()));
        if with_units {
            args.extend(action.units.iter().cloned());
        }
        CommandSpec::new("systemctl", args)
    };

    match action.action {
        SystemdOp::Start => live.then(|| make(&["start"], true, false)).into_iter().collect(),
        SystemdOp::Stop => live.then(|| make(&["stop"], true, false)).into_iter().collect(),
        SystemdOp::Restart => live.then(|| make(&["restart"], true, false)).into_iter().collect(),
        SystemdOp::DaemonReload => live
            .then(|| make(&["daemon-reload"], false, false))
            .into_iter()
            .collect(),
        SystemdOp::Enable => vec![make(&["enable"], true, true)],
        SystemdOp::Disable => vec![make(&["disable"], true, true)],
        SystemdOp::Mask => vec![make(&["mask"], true, true)],
        SystemdOp::Unmask => vec![make(&["unmask"], true, true)],
        SystemdOp::EnableNow => {
            if live {
                vec![make(&["enable", "--now"], true, false)]
            } else {
                vec![make(&["enable"], true, true)]
            }
        }
        SystemdOp::DisableNow => {
            if live {
                vec![make(&["disable", "--now"], true, false)]
            } else {
                vec![make(&["disable"], true, true)]
            }
        }
        SystemdOp::StopAndMask => {
            if live {
                vec![make(&["stop"], true, false), make(&["mask"], true, false)]
            } else {
                vec![make(&["mask"], true, true)]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::actions::shell::CommandResult;

    struct MockRunner {
        calls: Mutex<Vec<Vec<String>>>,
        exit_code: i32,
    }

    impl MockRunner {
        fn ok() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                exit_code: 0,
            }
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
            self.calls.lock().expect("lock").push(spec.args.clone());
            Ok(CommandResult {
                exit_code: self.exit_code,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn live_systemd_runs_stop_and_mask_in_order() {
        let runner = MockRunner::ok();
        let action = SystemdAction {
            action: SystemdOp::StopAndMask,
            units: vec!["packagekit".into()],
            ignore_missing: true,
        };
        execute_systemd(&runner, Path::new("/"), &action, true).expect("live systemd ok");

        let calls = runner.calls.lock().expect("lock");
        assert_eq!(
            *calls,
            vec![
                vec!["stop".to_owned(), "packagekit".to_owned()],
                vec!["mask".to_owned(), "packagekit".to_owned()],
            ]
        );
    }

    #[test]
    fn container_or_chroot_skips_runtime_ops_and_passes_root_for_mask() {
        let runner = MockRunner::ok();
        let stop = SystemdAction {
            action: SystemdOp::Stop,
            units: vec!["packagekit".into()],
            ignore_missing: false,
        };
        execute_systemd(&runner, Path::new("/"), &stop, false).expect("skip stop in container");
        assert!(runner.calls.lock().expect("lock").is_empty());

        let disable_now = SystemdAction {
            action: SystemdOp::DisableNow,
            units: vec!["sleep-rfkill".into()],
            ignore_missing: false,
        };
        execute_systemd(&runner, Path::new("/mnt"), &disable_now, true).expect("chroot disable");
        let calls = runner.calls.lock().expect("lock");
        assert_eq!(
            *calls,
            vec![vec![
                "--root=/mnt".to_owned(),
                "disable".to_owned(),
                "sleep-rfkill".to_owned(),
            ]]
        );
    }
}
