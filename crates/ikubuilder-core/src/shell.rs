//! Execution of shell scriptlets and recipe actions.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use crate::error::{Context, Error, Result};
use crate::util::filtered_env;

/// Escape a value for use inside single quotes in a shell assignment.
pub fn shell_quote(value: &str) -> String {
    value.replace('\'', "'\\''")
}

/// Render a set of variables as shell assignments.
///
/// Variables whose value contains `$REVISION` are collected into
/// `revisionVariables` so that `updateRevisionVariables` can re-evaluate them
/// once the revision is known, exactly like HaikuPorter does.
pub fn variable_setters(variables: &BTreeMap<String, String>) -> String {
    let mut result = String::new();
    let mut revision_variables = Vec::new();
    for (name, value) in variables {
        result.push_str(name);
        result.push_str("='");
        result.push_str(&shell_quote(value));
        result.push_str("'\n");
        if value.contains("$REVISION") {
            revision_variables.push(name.clone());
        }
    }
    if !revision_variables.is_empty() {
        result.push_str("revisionVariables=\"");
        result.push_str(&revision_variables.join(" "));
        result.push_str("\"\n");
    }
    result
}

/// Build the environment for a shell invocation.
pub fn shell_env(extra: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut env = filtered_env();
    // Source archives extract with their original ownership. Make Git accept
    // the disposable build tree when a recipe invokes it.
    env.push(("GIT_CONFIG_COUNT".to_string(), "1".to_string()));
    env.push(("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()));
    env.push(("GIT_CONFIG_VALUE_0".to_string(), "*".to_string()));
    for (key, value) in extra {
        env.push((key.clone(), value.clone()));
    }
    env
}

/// Run `bash -c <script>` and return stdout.
pub fn run_shell(script: &str, env: &[(String, String)], cwd: impl AsRef<Path>) -> Result<String> {
    let cwd = cwd.as_ref();
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    let output = crate::util::run_capture(&mut command)
        .with_context(|| format!("running shell script in {}", cwd.display()))?;
    Ok(output.stdout)
}

/// Run `bash -c <script>`, forwarding every output line to `on_line`.
pub fn run_shell_streaming<F>(
    script: &str,
    env: &[(String, String)],
    cwd: impl AsRef<Path>,
    on_line: F,
) -> Result<()>
where
    F: FnMut(&str),
{
    let cwd = cwd.as_ref();
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    run_command_streaming(command, on_line)
        .with_context(|| format!("running shell script in {}", cwd.display()))
}

/// Spawn a pre-configured command and forward its stdout/stderr live.
///
/// The caller is responsible for working directory, environment and any
/// `pre_exec` setup (for example entering a chroot).
pub fn run_command_streaming<F>(mut command: Command, mut on_line: F) -> Result<()>
where
    F: FnMut(&str),
{
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("spawning command")?;

    // Forward stdout and stderr live while the child runs. Two reader threads
    // feed a channel; the caller's callback runs on this thread, preserving the
    // `FnMut` contract and making output visible as soon as a line is written.
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let (sender, receiver) = mpsc::channel::<String>();
    let stdout_sender = sender.clone();
    let out_thread = std::thread::spawn(move || stream_lines(stdout, stdout_sender));
    let stderr_sender = sender.clone();
    let err_thread = std::thread::spawn(move || stream_lines(stderr, stderr_sender));
    drop(sender);

    while let Ok(line) = receiver.recv() {
        on_line(&line);
    }

    let status = child.wait().context("waiting for command")?;
    let _ = out_thread.join();
    let _ = err_thread.join();

    if !status.success() {
        return Err(Error::Message(format!(
            "command failed with status {}",
            status
        )));
    }
    Ok(())
}

/// Read newline-delimited output from a pipe and send it to the forwarding
/// channel until EOF or until the receiver goes away.
fn stream_lines<R: Read>(reader: R, sender: mpsc::Sender<String>) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                while matches!(buffer.last(), Some(b'\n') | Some(b'\r')) {
                    buffer.pop();
                }
                let line = String::from_utf8_lossy(&buffer).into_owned();
                if sender.send(line).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Render a complete recipe action invoker for the given phase.
pub fn recipe_action_script(
    variables: &BTreeMap<String, String>,
    recipe_file: &Path,
    action: crate::recipe::Phase,
) -> String {
    let mut vars = variables.clone();
    vars.insert("fileToParse".to_string(), recipe_file.display().to_string());
    vars.insert("recipeAction".to_string(), action.as_str().to_string());
    format!(
        "{}{}",
        variable_setters(&vars),
        crate::scriptlets::RECIPE_ACTION
    )
}

/// Render the config evaluator script for a file and a set of supported keys.
pub fn config_evaluator_script(
    variables: &BTreeMap<String, String>,
    file: &Path,
    supported_keys: &str,
) -> String {
    let mut vars = variables.clone();
    vars.insert("fileToParse".to_string(), file.display().to_string());
    vars.insert(
        "supportedKeysPattern".to_string(),
        supported_keys.to_string(),
    );
    vars.insert(
        "recipePhases".to_string(),
        crate::scriptlets::recipe_phases_string(),
    );
    format!(
        "{}{}",
        variable_setters(&vars),
        crate::scriptlets::CONFIG_EVALUATOR
    )
}
