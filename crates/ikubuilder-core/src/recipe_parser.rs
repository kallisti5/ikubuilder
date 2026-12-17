//! Evaluation and parsing of recipe files.
//!
//! Recipes are shell scripts. We evaluate them with `bash`, collect the
//! supported attributes from the resulting environment, and convert them into
//! the typed model in [`crate::recipe`]. This is deliberately the same approach
//! the original HaikuPorter uses, because recipe syntax is, and will remain,
//! bash.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::architecture::Architectures;
use crate::error::{Error, Result};
use crate::recipe::{
    attribute, default_value, parse_architectures, AttrKind, AttributeDef, Phase, Recipe,
    SourceSpec, Value, RECIPE_ATTRIBUTES,
};
use crate::shell;
use crate::util;
use crate::version::natural_cmp;

/// Inputs required to evaluate a recipe.
pub struct ParseInput {
    pub path: PathBuf,
    pub prepared_path: PathBuf,
    pub base_name: String,
    pub version: String,
    pub category: String,
    pub shell_variables: BTreeMap<String, String>,
    pub allow_unsafe_sources: bool,
}

/// Evaluate and parse a recipe file.
pub fn parse_recipe(input: &ParseInput) -> Result<Recipe> {
    let is_meta_port = input.category == "meta-ports";

    // Recipes are evaluated from the port directory, so a relative prepared
    // recipe path would be resolved there instead of the process directory.
    let prepared_path = std::path::absolute(&input.prepared_path)?;
    let prepared = prepare_recipe_file(&input.path, &prepared_path)?;
    let parsed = evaluate(&prepared, &input.shell_variables, &input.path)?;

    build_recipe(input, parsed, is_meta_port)
}

/// Copy a recipe and inject `updateRevisionVariables` after each `REVISION`
/// assignment so that derived variables are recomputed once the revision is
/// known.
pub fn prepare_recipe_file(source: &Path, target: &Path) -> Result<PathBuf> {
    let contents = util::read_to_string(source)?;
    let revision = Regex::new(r#"(REVISION="[^"]*")"#).expect("valid regex");
    let mut prepared = String::with_capacity(contents.len() + 64);
    for line in contents.lines() {
        prepared.push_str(&revision.replace_all(line, "$1; updateRevisionVariables"));
        prepared.push('\n');
    }
    util::write_atomic(target, prepared.as_bytes())?;
    Ok(target.to_path_buf())
}

#[derive(Debug, Default)]
struct ParsedRecipe {
    /// extension -> attribute name -> index -> value
    extensions: BTreeMap<String, BTreeMap<String, BTreeMap<String, Value>>>,
    defined_phases: BTreeSet<Phase>,
}

fn evaluate(
    prepared_path: &Path,
    shell_variables: &BTreeMap<String, String>,
    original_path: &Path,
) -> Result<ParsedRecipe> {
    let supported: Vec<&str> = RECIPE_ATTRIBUTES.iter().map(|a| a.name).collect();
    let supported_pattern = supported.join("|");

    let script = shell::config_evaluator_script(shell_variables, prepared_path, &supported_pattern);
    let env = shell::shell_env(&BTreeMap::new());
    let cwd = original_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let output = shell::run_shell(&script, &env, &cwd).map_err(|error| {
        Error::recipe(
            original_path,
            format!("unable to evaluate recipe: {}", error),
        )
    })?;

    let mut parsed = ParsedRecipe::default();
    for line in output.lines() {
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }

        if let Some(phase) = key.strip_suffix("_DEFINED") {
            if let Some(phase) = Phase::parse(phase) {
                parsed.defined_phases.insert(phase);
            }
            continue;
        }

        let Some((def, extension, index)) = resolve_key(key) else {
            continue;
        };

        let value = parse_value(def, raw_value, original_path)?;
        parsed
            .extensions
            .entry(extension)
            .or_default()
            .entry(def.name.to_string())
            .or_default()
            .insert(index, value);
    }

    Ok(parsed)
}

/// Resolve a possibly suffixed/indexed shell key into `(definition, extension,
/// index)`.
fn resolve_key(key: &str) -> Option<(&'static AttributeDef, String, String)> {
    if let Some(def) = attribute(key) {
        return Some((def, String::new(), "1".to_string()));
    }

    let parts: Vec<&str> = key.split('_').collect();
    let mut prefix = String::new();
    for (position, part) in parts.iter().enumerate() {
        if !prefix.is_empty() {
            prefix.push('_');
        }
        prefix.push_str(part);

        if let Some(def) = attribute(&prefix) {
            let rest = &parts[position + 1..];
            if def.extendable != crate::recipe::Extendable::No {
                return Some((def, rest.join("_"), "1".to_string()));
            }
            if def.indexable {
                if rest.is_empty() {
                    return Some((def, String::new(), "1".to_string()));
                }
                if rest.len() == 1 && rest[0].chars().all(|c| c.is_ascii_digit()) {
                    return Some((def, String::new(), rest[0].to_string()));
                }
            }
            return None;
        }
    }
    None
}

fn parse_value(def: &AttributeDef, raw: &str, path: &Path) -> Result<Value> {
    let raw = raw.replace("\\n", "\n");
    Ok(match def.kind {
        AttrKind::Str => Value::Str(raw),
        AttrKind::Int => Value::Int(raw.trim().parse::<i64>().map_err(|_| {
            Error::recipe(
                path,
                format!("value '{}' for {} is not an integer", raw.trim(), def.name),
            )
        })?),
        AttrKind::List => Value::List(split_list(&raw)),
        AttrKind::Lines => Value::Lines(trim_lines(&raw)),
        AttrKind::Requires | AttrKind::Provides => {
            let values = split_list(&raw)
                .into_iter()
                .map(|value| value.to_ascii_lowercase())
                .collect::<Vec<_>>();
            for value in &values {
                if let Some(first) = value.split_whitespace().next() {
                    if first.contains('-') {
                        return Err(Error::recipe(
                            path,
                            format!(
                                "dashes are not allowed in provides/requires declarations ({} in {})",
                                value, def.name
                            ),
                        ));
                    }
                }
            }
            Value::List(values)
        }
        AttrKind::Bool => match raw.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" => Value::Bool(true),
            "no" | "false" | "" => Value::Bool(false),
            other => {
                return Err(Error::recipe(
                    path,
                    format!("value '{}' for {} must be yes or no", other, def.name),
                ))
            }
        },
        AttrKind::Phase => Value::Phase(Phase::parse(raw.trim()).ok_or_else(|| {
            Error::recipe(
                path,
                format!(
                    "value '{}' for {} is not one of PATCH, BUILD, INSTALL, TEST",
                    raw.trim(),
                    def.name
                ),
            )
        })?),
        AttrKind::Archs => Value::Architectures(
            parse_architectures(&raw).map_err(|message| Error::recipe(path, message))?,
        ),
        AttrKind::Machine => Value::Machine(raw.trim().to_ascii_lowercase()),
    })
}

fn split_list(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

fn trim_lines(value: &str) -> Vec<String> {
    let mut lines: Vec<String> = value
        .lines()
        .map(str::trim)
        .map(ToString::to_string)
        .collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn build_recipe(input: &ParseInput, parsed: ParsedRecipe, is_meta_port: bool) -> Result<Recipe> {
    if !parsed.extensions.contains_key("") {
        return Err(Error::recipe(
            &input.path,
            "no base package defined".to_string(),
        ));
    }

    let mut base = crate::recipe::PackageKeys::default();

    // Build the base package first so sub-packages can inherit from it.
    let base_raw = parsed.extensions.get("").expect("checked above");
    for def in RECIPE_ATTRIBUTES {
        let present = base_raw.get(def.name);
        if let Some(values) = present {
            apply_values(&mut base, def, values);
        } else {
            let optional_for_meta = is_meta_port && matches!(def.name, "HOMEPAGE" | "SOURCE_URI");
            if def.required && !optional_for_meta && def.name != "REVISION" {
                return Err(Error::recipe(&input.path, format!("no {} found", def.name)));
            }
            base.set(def.name, "1", default_value(def));
        }
    }

    // PACKAGE_NAME/PACKAGE_VERSION must not be set on the main package.
    if base_raw
        .get("PACKAGE_NAME")
        .and_then(|values| values.get("1"))
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
    {
        return Err(Error::recipe(
            &input.path,
            "setting a custom name for the main package isn't supported; rename the recipe instead",
        ));
    }
    if base_raw
        .get("PACKAGE_VERSION")
        .and_then(|values| values.get("1"))
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
    {
        return Err(Error::recipe(
            &input.path,
            "setting a custom version for the main package isn't supported; rename the recipe instead",
        ));
    }

    validate_package(&input.path, &input.base_name, &base)?;

    let mut packages = BTreeMap::new();
    for (extension, raw) in &parsed.extensions {
        if extension.is_empty() {
            if !base.provides.is_empty() {
                packages.insert(String::new(), base.clone());
            }
            continue;
        }

        let mut package = crate::recipe::PackageKeys::default();
        let mut has_package_attrs = false;
        for def in RECIPE_ATTRIBUTES {
            match def.extendable {
                crate::recipe::Extendable::No => {}
                crate::recipe::Extendable::Default => {
                    has_package_attrs = true;
                    if let Some(values) = raw.get(def.name) {
                        apply_values(&mut package, def, values);
                    } else {
                        package.set(def.name, "1", default_value(def));
                    }
                }
                crate::recipe::Extendable::Inherited => {
                    has_package_attrs = true;
                    if let Some(values) = raw.get(def.name) {
                        apply_values(&mut package, def, values);
                    }
                }
            }
        }
        if has_package_attrs {
            package.inherit_from(&base, extension);
            if package.provides.is_empty() {
                return Err(Error::recipe(
                    &input.path,
                    format!("sub-package '{}' does not define PROVIDES", extension),
                ));
            }
            packages.insert(extension.clone(), package);
        }
    }

    if packages.is_empty() {
        return Err(Error::recipe(
            &input.path,
            "recipe does not define any package (no PROVIDES found)".to_string(),
        ));
    }

    let revision = base.revision;
    let full_version = format!("{}-{}", input.version, revision);
    let revisioned_name = format!("{}-{}", input.base_name, full_version);

    let mut sources = Vec::new();
    let mut indices: Vec<&String> = base.source_uri.keys().collect();
    // Ensure the main source (index "1") is first. Additional indexed sources
    // such as "001" compare equal to "1" naturally, so use an explicit
    // primary-source rule before falling back to natural ordering.
    indices.sort_by(|a, b| {
        let a_main = a.as_str() == "1";
        let b_main = b.as_str() == "1";
        match (a_main, b_main) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => natural_cmp(a, b),
        }
    });
    for index in indices {
        let uris = base.source_uri.get(index).cloned().unwrap_or_default();
        if uris.is_empty() {
            continue;
        }
        sources.push(SourceSpec {
            index: index.clone(),
            uris,
            filename: base.source_filename.get(index).cloned(),
            checksum: base.checksum_sha256.get(index).cloned(),
            source_dir: base.source_dir.get(index).cloned(),
            patches: base.patches.get(index).cloned().unwrap_or_default(),
        });
    }

    if sources.is_empty() && !is_meta_port {
        return Err(Error::recipe(
            &input.path,
            "SOURCE_URI is empty".to_string(),
        ));
    }

    let checksum_present = sources
        .iter()
        .any(|source| source.checksum.as_deref().is_some_and(|c| !c.is_empty()));
    if !checksum_present && !input.allow_unsafe_sources && !is_meta_port {
        return Err(Error::recipe(
            &input.path,
            "no CHECKSUM_SHA256 found in recipe".to_string(),
        ));
    }

    let mut shell_variables = input.shell_variables.clone();
    shell_variables.insert("portRevision".to_string(), revision.to_string());
    shell_variables.insert("portFullVersion".to_string(), full_version.clone());
    shell_variables.insert("portRevisionedName".to_string(), revisioned_name.clone());

    Ok(Recipe {
        path: input.path.clone(),
        base_name: input.base_name.clone(),
        version: input.version.clone(),
        category: input.category.clone(),
        revision,
        full_version,
        revisioned_name,
        base,
        packages,
        sources,
        defined_phases: parsed.defined_phases,
        shell_variables,
    })
}

fn apply_values(
    package: &mut crate::recipe::PackageKeys,
    def: &AttributeDef,
    values: &BTreeMap<String, Value>,
) {
    if def.indexable {
        for (index, value) in values {
            package.set(def.name, index, value.clone());
        }
    } else if let Some(value) = values.get("1") {
        package.set(def.name, "1", value.clone());
    }
}

fn validate_package(path: &Path, name: &str, package: &crate::recipe::PackageKeys) -> Result<()> {
    if package.summary.is_empty() {
        return Err(Error::recipe(path, "no SUMMARY found".to_string()));
    }
    if package.summary.contains('\n') {
        return Err(Error::recipe(
            path,
            "SUMMARY must be a single line of text".to_string(),
        ));
    }
    if package
        .summary
        .to_ascii_lowercase()
        .starts_with(&name.to_ascii_lowercase())
    {
        return Err(Error::recipe(
            path,
            "SUMMARY cannot start with the name of the port".to_string(),
        ));
    }
    if package
        .summary
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
    {
        return Err(Error::recipe(
            path,
            "SUMMARY must start with a capital letter".to_string(),
        ));
    }
    if package.summary.ends_with('.') {
        return Err(Error::recipe(path, "SUMMARY cannot end in '.'".to_string()));
    }
    if package.summary.matches(' ').count() < 2 {
        return Err(Error::recipe(
            path,
            "SUMMARY must have at least 3 words".to_string(),
        ));
    }
    if package.summary.len() > 80 {
        return Err(Error::recipe(
            path,
            "SUMMARY exceeds 80 characters".to_string(),
        ));
    }

    if package.description.is_empty() {
        return Err(Error::recipe(path, "no DESCRIPTION found".to_string()));
    }
    if package.description.join("") == package.summary {
        return Err(Error::recipe(
            path,
            "DESCRIPTION cannot be the same as SUMMARY".to_string(),
        ));
    }

    if package.copyright.is_empty() {
        return Err(Error::recipe(path, "no COPYRIGHT found".to_string()));
    }
    let copyright = package.copyright.join("\n");
    if copyright.contains('@') {
        return Err(Error::recipe(
            path,
            "COPYRIGHT must not contain e-mail addresses".to_string(),
        ));
    }
    let lower = copyright.to_ascii_lowercase();
    if lower.contains("copyright") || lower.contains("(c)") || copyright.contains('©') {
        return Err(Error::recipe(
            path,
            "COPYRIGHT must not contain \"COPYRIGHT\", \"(C)\" or ©".to_string(),
        ));
    }

    if package.license.is_empty() {
        return Err(Error::recipe(path, "no LICENSE found".to_string()));
    }

    if package.architectures.is_empty() {
        return Err(Error::recipe(path, "no ARCHITECTURES found".to_string()));
    }
    if let Err(message) = crate::recipe::validate_architecture_list(
        &package.architectures,
        &path.display().to_string(),
    ) {
        return Err(Error::recipe(path, message));
    }

    Ok(())
}

/// Convenience wrapper used by linting and tests: evaluate a recipe located in
/// a standard ports tree layout.
pub fn parse_recipe_file(
    path: &Path,
    category: &str,
    base_name: &str,
    version: &str,
    shell_variables: &BTreeMap<String, String>,
    prepared_path: &Path,
) -> Result<Recipe> {
    parse_recipe(&ParseInput {
        path: path.to_path_buf(),
        prepared_path: prepared_path.to_path_buf(),
        base_name: base_name.to_string(),
        version: version.to_string(),
        category: category.to_string(),
        shell_variables: shell_variables.clone(),
        allow_unsafe_sources: false,
    })
}

/// The set of attribute names understood by the evaluator.
pub fn supported_attribute_names() -> Vec<&'static str> {
    RECIPE_ATTRIBUTES.iter().map(|def| def.name).collect()
}

/// Turn an `ARCHITECTURES` value into a map. Exposed for tests and tooling.
pub fn architectures_from_str(value: &str) -> Result<Architectures> {
    parse_architectures(value).map_err(Error::msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_indexed_key() {
        let (def, extension, index) = resolve_key("SOURCE_URI_2").unwrap();
        assert_eq!(def.name, "SOURCE_URI");
        assert_eq!(extension, "");
        assert_eq!(index, "2");
    }

    #[test]
    fn resolves_extension_key() {
        let (def, extension, index) = resolve_key("PROVIDES_devel").unwrap();
        assert_eq!(def.name, "PROVIDES");
        assert_eq!(extension, "devel");
        assert_eq!(index, "1");
    }

    #[test]
    fn rejects_unknown_suffix() {
        assert!(resolve_key("BUILD_REQUIRES_devel").is_none());
    }

    #[test]
    fn architectures_parse() {
        let archs = architectures_from_str("all !x86_gcc2").unwrap();
        assert_eq!(
            archs.get("x86_gcc2"),
            Some(crate::architecture::Status::Broken)
        );
        assert_eq!(
            archs.get("x86_64"),
            Some(crate::architecture::Status::Stable)
        );
    }

    #[test]
    fn lists_skip_comment_lines() {
        let values = split_list("\n\tfoo = 1.0\n\t# comment\n\tbar = 2.0\n\t#\n");
        assert_eq!(values, vec!["foo = 1.0", "bar = 2.0"]);
    }
}
