//! Execution of shell scriptlets and recipe actions.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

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
    mut on_line: F,
) -> Result<()>
where
    F: FnMut(&str),
{
    let cwd = cwd.as_ref();
    let mut child = Command::new("bash")
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawning shell script in {}", cwd.display()))?;

    // Interleave stdout and stderr by reading both pipes on separate threads
    // and forwarding complete lines through a shared sink.
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink_out = sink.clone();
    let out_thread = std::thread::spawn(move || {
        for line in BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            sink_out.lock().unwrap().push(line);
        }
    });
    let sink_err = sink.clone();
    let err_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr)
            .lines()
            .map_while(std::result::Result::ok)
        {
            sink_err.lock().unwrap().push(line);
        }
    });

    let status = child.wait().context("waiting for shell script")?;
    let _ = out_thread.join();
    let _ = err_thread.join();

    let lines = std::mem::take(&mut *sink.lock().unwrap());
    for line in &lines {
        on_line(line);
    }

    if !status.success() {
        return Err(Error::Message(format!(
            "recipe action failed with status {}",
            status
        )));
    }
    Ok(())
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
