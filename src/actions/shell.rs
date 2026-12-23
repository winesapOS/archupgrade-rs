use std::collections::BTreeMap;
use std::process::Command;

use tracing::{debug, warn};

use crate::error::AppError;
use crate::spec::schema::{DetailedShellAction, ShellAction};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub as_user: Option<String>,
}

impl CommandSpec {
    #[must_use]
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            env: BTreeMap::new(),
            as_user: None,
        }
    }

    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    #[must_use]
    pub fn with_user(mut self, user: Option<String>) -> Self {
        self.as_user = user;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandResult {
    #[must_use]
    pub const fn success(&self) -> bool {
        self.exit_code == 0
    }
}

pub trait CommandRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
        let mut cmd = build_system_command(spec);

        debug!(
            program = %spec.program,
            args = ?spec.args,
            as_user = ?spec.as_user,
            "executing external command"
        );

        let output = cmd.output().map_err(|err| AppError::io(&spec.program, err))?;
        let exit_code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        Ok(CommandResult {
            exit_code,
            stdout,
            stderr,
        })
    }
}

fn build_system_command(spec: &CommandSpec) -> Command {
    if let Some(user) = &spec.as_user {
        let mut c = Command::new("sudo");
        c.args(["-H", "-u", user, "--"]);
        if !spec.env.is_empty() {
            c.arg("env");
            for (k, v) in &spec.env {
                c.arg(format!("{k}={v}"));
            }
        }
        c.arg(&spec.program);
        c.args(&spec.args);
        c
    } else {
        let mut c = Command::new(&spec.program);
        c.args(&spec.args);
        for (k, v) in &spec.env {
            c.env(k, v);
        }
        c
    }
}

pub fn execute_shell(
    runner: &dyn CommandRunner,
    action: &ShellAction,
    env: &BTreeMap<String, String>,
) -> Result<CommandResult, AppError> {
    let (command, as_user, ignore_errors) = match action {
        ShellAction::Simple(cmd) => (cmd.as_str(), None, false),
        ShellAction::Detailed(DetailedShellAction {
            command,
            as_user,
            ignore_errors,
        }) => (command.as_str(), as_user.clone(), *ignore_errors),
    };

    let spec = CommandSpec::new("/bin/sh", ["-c", command])
        .with_env(env.clone())
        .with_user(as_user);
    let result = runner.run(&spec)?;

    if !result.success() {
        if ignore_errors {
            warn!(
                command,
                exit_code = result.exit_code,
                stderr = %result.stderr.trim(),
                "shell command failed but ignore_errors is enabled"
            );
        } else {
            return Err(AppError::CommandFailed {
                program: format!("/bin/sh -c '{command}'"),
                exit_code: result.exit_code,
                stderr: result.stderr.trim().to_owned(),
            });
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct RecordingRunner {
        specs: Mutex<Vec<CommandSpec>>,
        exit_code: i32,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, spec: &CommandSpec) -> Result<CommandResult, AppError> {
            self.specs.lock().expect("lock").push(spec.clone());
            Ok(CommandResult {
                exit_code: self.exit_code,
                stdout: String::new(),
                stderr: if self.exit_code == 0 {
                    String::new()
                } else {
                    "boom".to_owned()
                },
            })
        }
    }

    #[test]
    fn executes_real_shell_command_with_injected_env() {
        let mut env = BTreeMap::new();
        env.insert("ARCHUPGRADE_DISTRO".to_owned(), "arch".to_owned());
        env.insert("ARCHUPGRADE_BIN".to_owned(), "/usr/bin/archupgrade".to_owned());

        let result = execute_shell(
            &SystemCommandRunner,
            &ShellAction::Simple("printf '%s:%s' \"$ARCHUPGRADE_DISTRO\" \"$ARCHUPGRADE_BIN\"".into()),
            &env,
        )
        .expect("shell command succeeds");

        assert!(result.success());
        assert_eq!(result.stdout, "arch:/usr/bin/archupgrade");
    }

    #[test]
    fn supports_as_user_and_ignore_errors() {
        let runner = RecordingRunner {
            specs: Mutex::new(Vec::new()),
            exit_code: 1,
        };
        let action = ShellAction::Detailed(DetailedShellAction {
            command: "whoami".into(),
            as_user: Some("winesap".into()),
            ignore_errors: true,
        });

        let res = execute_shell(&runner, &action, &BTreeMap::new()).expect("ignore_errors suppresses error");
        assert!(!res.success());

        let captured = runner.specs.lock().expect("lock");
        assert_eq!(captured[0].as_user.as_deref(), Some("winesap"));
        assert_eq!(captured[0].program, "/bin/sh");
    }

    #[test]
    fn propagates_failure_when_ignore_errors_is_false() {
        let runner = RecordingRunner {
            specs: Mutex::new(Vec::new()),
            exit_code: 42,
        };
        let err = execute_shell(&runner, &ShellAction::Simple("false".into()), &BTreeMap::new())
            .expect_err("non-zero shell must fail");
        assert!(err.to_string().contains("exit code 42"));
    }

    #[test]
    fn build_system_command_uses_sudo_set_home_and_env_wrapper_for_as_user() {
        let mut env = BTreeMap::new();
        env.insert("ARCHUPGRADE_DISTRO".to_owned(), "arch".to_owned());
        let spec = CommandSpec::new("/usr/bin/flatpak", ["repair", "--user"])
            .with_user(Some("winesap".to_owned()))
            .with_env(env);
        let cmd = build_system_command(&spec);
        assert_eq!(cmd.get_program(), "sudo");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            vec![
                "-H",
                "-u",
                "winesap",
                "--",
                "env",
                "ARCHUPGRADE_DISTRO=arch",
                "/usr/bin/flatpak",
                "repair",
                "--user",
            ]
        );
    }
}
