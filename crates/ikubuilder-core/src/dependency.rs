//! Resolvable expressions, provides matching and build planning.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::package::{DependencyInfo, Package, PackageArtifact};
use crate::port::Port;
use crate::recipe::SourceSpec;
use crate::scriptlets;
use crate::version::version_cmp;

/// A versioned or unversioned name provided by a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolvable {
    pub name: String,
    pub version: Option<String>,
    pub compatible_version: Option<String>,
}

impl Resolvable {
    pub fn parse(value: &str) -> Self {
        static PATTERN: OnceLock<Regex> = OnceLock::new();
        let pattern = PATTERN.get_or_init(|| {
            Regex::new(
                r"(?i)^([^\s=]+)\s*(?:=\s*([^\s]+)\s*(?:(?:\(compatible|compat)\s*>=\s*([^\s)]+))?)?",
            )
            .expect("valid resolvable pattern")
        });

        let value = value.trim();
        if let Some(captures) = pattern.captures(value) {
            Resolvable {
                name: captures
                    .get(1)
                    .map(|m| m.as_str().to_ascii_lowercase())
                    .unwrap_or_default(),
                version: captures.get(2).map(|m| m.as_str().to_string()),
                compatible_version: captures.get(3).map(|m| m.as_str().to_string()),
            }
        } else {
            Resolvable {
                name: value.to_ascii_lowercase(),
                version: None,
                compatible_version: None,
            }
        }
    }

    pub fn unversioned_name(&self) -> &str {
        &self.name
    }
}

/// A requirement like `lib:libz >= 1.2`, optionally qualified with `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvableExpression {
    pub name: String,
    pub operator: Option<String>,
    pub version: Option<String>,
    pub base: bool,
}

impl ResolvableExpression {
    pub fn parse(value: &str, ignore_base: bool) -> Self {
        static PATTERN: OnceLock<Regex> = OnceLock::new();
        let pattern = PATTERN.get_or_init(|| {
            Regex::new(r"^([^\s=!<>]+)\s*([=!<>]+)?\s*([^\s]+)?").expect("valid expression")
        });

        let value = value.trim();
        let base = !ignore_base && value.ends_with(" base");
        if let Some(captures) = pattern.captures(value) {
            ResolvableExpression {
                name: captures
                    .get(1)
                    .map(|m| m.as_str().to_ascii_lowercase())
                    .unwrap_or_default(),
                operator: captures.get(2).map(|m| m.as_str().to_string()),
                version: captures.get(3).map(|m| m.as_str().to_string()),
                base,
            }
        } else {
            ResolvableExpression {
                name: value.to_ascii_lowercase(),
                operator: None,
                version: None,
                base,
            }
        }
    }

    pub fn matches_provide(&self, provide: &Resolvable) -> bool {
        if self.name != provide.name {
            return false;
        }
        let Some(operator) = &self.operator else {
            return true;
        };
        let Some(required) = &self.version else {
            return true;
        };
        let Some(provided) = &provide.version else {
            return false;
        };
        let ordering = version_cmp(provided, required);
        match operator.as_str() {
            "=" | "==" => ordering == std::cmp::Ordering::Equal,
            "!=" => ordering != std::cmp::Ordering::Equal,
            ">" => ordering == std::cmp::Ordering::Greater,
            ">=" => ordering != std::cmp::Ordering::Less,
            "<" => ordering == std::cmp::Ordering::Less,
            "<=" => ordering != std::cmp::Ordering::Greater,
            _ => false,
        }
    }
}

impl std::fmt::Display for ResolvableExpression {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)?;
        if let (Some(operator), Some(version)) = (&self.operator, &self.version) {
            write!(f, " {} {}", operator, version)?;
        }
        if self.base {
            f.write_str(" base")?;
        }
        Ok(())
    }
}

/// A package as seen by the resolver: either derived from a recipe or from an
/// existing `.DependencyInfo`/package on disk.
#[derive(Debug, Clone)]
pub struct PackageRecord {
    pub name: String,
    pub version: String,
    pub revision: u32,
    pub architecture: String,
    pub provides: Vec<Resolvable>,
    pub requires: Vec<String>,
    pub build_requires: Vec<String>,
    pub build_prerequires: Vec<String>,
    pub test_requires: Vec<String>,
    pub hpkg_name: Option<String>,
    pub port_id: Option<String>,
    pub extension: Option<String>,
    pub present: bool,
}

impl PackageRecord {
    pub fn versioned_name(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    pub fn revisioned_name(&self) -> String {
        format!("{}-{}-{}", self.name, self.version, self.revision)
    }

    pub fn from_package(port_id: &str, package: &Package) -> Self {
        PackageRecord {
            name: package.name.clone(),
            version: package.version.clone(),
            revision: package.revision,
            architecture: package.architecture.to_string(),
            provides: package
                .keys
                .provides
                .iter()
                .map(|provide| Resolvable::parse(provide))
                .collect(),
            requires: package.keys.requires.clone(),
            build_requires: package.keys.build_requires.clone(),
            build_prerequires: package.keys.build_prerequires.clone(),
            test_requires: package.keys.test_requires.clone(),
            hpkg_name: Some(package.hpkg_name()),
            port_id: Some(port_id.to_string()),
            extension: Some(package.extension.clone()),
            present: false,
        }
    }

    pub fn from_dependency_info(info: &DependencyInfo, present: bool) -> Self {
        PackageRecord {
            name: info.name.clone(),
            version: info.version.clone(),
            revision: info.revision,
            architecture: info.architecture.clone(),
            provides: info
                .provides
                .iter()
                .map(|provide| Resolvable::parse(provide))
                .collect(),
            requires: info.requires.clone(),
            build_requires: info.build_requires.clone(),
            build_prerequires: info.build_prerequires.clone(),
            test_requires: info.test_requires.clone(),
            hpkg_name: None,
            port_id: None,
            extension: None,
            present,
        }
    }

    fn satisfying_version(&self, expression: &ResolvableExpression) -> Option<String> {
        self.provides
            .iter()
            .filter(|provide| expression.matches_provide(provide))
            .filter_map(|provide| provide.version.clone())
            .max_by(|a, b| version_cmp(a, b))
    }

    fn matches(&self, expression: &ResolvableExpression) -> bool {
        self.provides
            .iter()
            .any(|provide| expression.matches_provide(provide))
    }

    pub fn is_source(&self) -> bool {
        self.architecture == "source" || self.extension.as_deref() == Some("source")
    }
}

/// An index of provides.
#[derive(Debug, Default, Clone)]
pub struct ProvidesIndex {
    by_name: BTreeMap<String, Vec<PackageRecord>>,
}

impl ProvidesIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, record: PackageRecord) {
        for provide in &record.provides {
            self.by_name
                .entry(provide.name.clone())
                .or_default()
                .push(record.clone());
        }
    }

    pub fn find(&self, expression: &ResolvableExpression) -> Option<PackageRecord> {
        let candidates = self.by_name.get(&expression.name)?;
        let mut matches: Vec<&PackageRecord> = candidates
            .iter()
            .filter(|record| !record.is_source())
            .filter(|record| record.matches(expression))
            .collect();
        if matches.is_empty() {
            return None;
        }

        matches.sort_by(|a, b| {
            b.present
                .cmp(&a.present)
                .then_with(|| {
                    let va = a
                        .satisfying_version(expression)
                        .unwrap_or_else(|| a.version.clone());
                    let vb = b
                        .satisfying_version(expression)
                        .unwrap_or_else(|| b.version.clone());
                    version_cmp(&vb, &va)
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        Some(matches[0].clone())
    }
}

/// A single unit of work in a build plan.
#[derive(Debug, Clone)]
pub struct BuildPlanItem {
    pub port_id: String,
    pub port_name: String,
    pub version: String,
    pub revision: u32,
    pub category: String,
    pub recipe_path: PathBuf,
    pub produces: Vec<PackageArtifact>,
    pub dependencies: Vec<DependencyArtifact>,
    pub missing: Vec<String>,
    pub present: Vec<String>,
}

/// A dependency package that must be available on the builder.
#[derive(Debug, Clone)]
pub struct DependencyArtifact {
    pub versioned_name: String,
    pub hpkg_name: String,
    pub present: bool,
}

/// A package that could be pre-seeded to break a dependency cycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleBreakCandidate {
    pub package: String,
    pub revisioned_name: String,
    pub hpkg_name: Option<String>,
    pub satisfies: String,
    pub required_by: String,
}

/// One circular dependency path found by [`BuildGraph::analyze`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyCycle {
    pub ports: Vec<String>,
    pub edges: Vec<String>,
    pub candidates: Vec<CycleBreakCandidate>,
}

/// Result of analyzing a dependency graph without stopping at the first error.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DependencyAnalysis {
    pub cycles: Vec<DependencyCycle>,
    pub unresolved: Vec<String>,
}

/// Compute an ordered build plan for the given targets.
pub struct BuildGraph<'a> {
    ports: &'a [Port],
    port_by_id: BTreeMap<String, usize>,
    name_to_ids: BTreeMap<String, Vec<String>>,
    index: ProvidesIndex,
    available: BTreeSet<String>,
    implicit: BTreeSet<String>,
}

impl<'a> BuildGraph<'a> {
    pub fn new(
        ports: &'a [Port],
        extra_records: Vec<PackageRecord>,
        available: BTreeSet<String>,
        implicit: BTreeSet<String>,
    ) -> Self {
        let mut port_by_id = BTreeMap::new();
        let mut name_to_ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut index = ProvidesIndex::new();

        for (position, port) in ports.iter().enumerate() {
            port_by_id.insert(port.id(), position);
            name_to_ids
                .entry(port.name.clone())
                .or_default()
                .push(port.id());
            for package in &port.packages {
                if package.is_source() {
                    continue;
                }
                index.add(PackageRecord::from_package(&port.id(), package));
            }
        }
        for record in extra_records {
            index.add(record);
        }

        BuildGraph {
            ports,
            port_by_id,
            name_to_ids,
            index,
            available,
            implicit,
        }
    }

    /// Resolve a list of target port IDs (or names) into an ordered plan.
    pub fn resolve(&self, targets: &[String]) -> Result<Vec<BuildPlanItem>> {
        let mut resolved = Vec::new();
        let mut state: BTreeMap<String, VisitState> = BTreeMap::new();
        let mut stack: Vec<VisitFrame> = Vec::new();

        for target in targets {
            let port_id = self.resolve_port_id(target)?;
            self.visit(&port_id, true, None, &mut state, &mut stack, &mut resolved)?;
        }

        Ok(resolved)
    }

    /// Analyze the graph for all reachable dependency cycles and unresolved
    /// requirements instead of stopping at the first cycle.
    pub fn analyze(&self, targets: &[String]) -> Result<DependencyAnalysis> {
        let mut analysis = DependencyAnalysis::default();
        let mut state: BTreeMap<String, VisitState> = BTreeMap::new();
        let mut stack: Vec<AnalysisFrame> = Vec::new();
        let mut seen_cycles: BTreeSet<Vec<String>> = BTreeSet::new();

        for target in targets {
            let port_id = self.resolve_port_id(target)?;
            self.analyze_visit(
                &port_id,
                true,
                None,
                &mut state,
                &mut stack,
                &mut analysis,
                &mut seen_cycles,
            )?;
        }

        analysis.unresolved.sort();
        analysis.unresolved.dedup();
        Ok(analysis)
    }

    #[allow(clippy::too_many_arguments)]
    fn analyze_visit(
        &self,
        port_id: &str,
        is_root: bool,
        via: Option<AnalysisEdge>,
        state: &mut BTreeMap<String, VisitState>,
        stack: &mut Vec<AnalysisFrame>,
        analysis: &mut DependencyAnalysis,
        seen_cycles: &mut BTreeSet<Vec<String>>,
    ) -> Result<()> {
        match state.get(port_id) {
            Some(VisitState::Done) => return Ok(()),
            Some(VisitState::Visiting) => {
                if let Some(edge) = via.as_ref() {
                    record_analysis_cycle(stack, edge, port_id, analysis, seen_cycles);
                }
                return Ok(());
            }
            None => {}
        }
        state.insert(port_id.to_string(), VisitState::Visiting);
        stack.push(AnalysisFrame {
            port_id: port_id.to_string(),
            via,
        });

        let position = *self
            .port_by_id
            .get(port_id)
            .ok_or_else(|| Error::Resolution(format!("unknown port '{}'", port_id)))?;
        let port = &self.ports[position];

        for requirement in requirements_for(port, is_root) {
            let expression = ResolvableExpression::parse(&requirement.value, false);
            if expression.name.is_empty() || self.implicit.contains(&expression.name) {
                continue;
            }

            if let Some(provider) = self.index.find(&expression) {
                if provider.port_id.as_deref() == Some(port_id) || self.is_present(&provider) {
                    continue;
                }
                if let Some(provider_port_id) = &provider.port_id {
                    let edge = AnalysisEdge {
                        from: port_id.to_string(),
                        to: provider_port_id.clone(),
                        requirement: requirement.clone(),
                        provider: provider.revisioned_name(),
                        provider_package: provider.name.clone(),
                        provider_hpkg: provider.hpkg_name.clone(),
                    };
                    self.analyze_visit(
                        provider_port_id,
                        false,
                        Some(edge),
                        state,
                        stack,
                        analysis,
                        seen_cycles,
                    )?;
                } else {
                    analysis.unresolved.push(format!(
                        "requirement '{}' of '{}' ({}) is not available and cannot be built",
                        expression,
                        port_id,
                        requirement.source()
                    ));
                }
            } else if !self.is_available(&expression.name) {
                analysis.unresolved.push(format!(
                    "requirement '{}' of '{}' ({}) could not be resolved",
                    expression,
                    port_id,
                    requirement.source()
                ));
            }
        }

        state.insert(port_id.to_string(), VisitState::Done);
        stack.pop();
        Ok(())
    }

    fn resolve_port_id(&self, target: &str) -> Result<String> {
        if self.port_by_id.contains_key(target) {
            return Ok(target.to_string());
        }
        let ids = self.name_to_ids.get(target).ok_or_else(|| {
            Error::Resolution(format!("port '{}' not found in repository", target))
        })?;
        ids.iter()
            .max_by(|a, b| {
                let va = self.ports[self.port_by_id[*a]].version.clone();
                let vb = self.ports[self.port_by_id[*b]].version.clone();
                version_cmp(&va, &vb)
            })
            .cloned()
            .ok_or_else(|| Error::Resolution(format!("port '{}' has no versions", target)))
    }

    fn visit(
        &self,
        port_id: &str,
        is_root: bool,
        via: Option<DependencyEdge>,
        state: &mut BTreeMap<String, VisitState>,
        stack: &mut Vec<VisitFrame>,
        resolved: &mut Vec<BuildPlanItem>,
    ) -> Result<()> {
        match state.get(port_id) {
            Some(VisitState::Done) => return Ok(()),
            Some(VisitState::Visiting) => {
                let error = format_cycle(stack, via.as_ref(), port_id);
                return Err(Error::Resolution(error));
            }
            None => {}
        }
        state.insert(port_id.to_string(), VisitState::Visiting);
        stack.push(VisitFrame {
            port_id: port_id.to_string(),
            via,
        });

        let position = *self
            .port_by_id
            .get(port_id)
            .ok_or_else(|| Error::Resolution(format!("unknown port '{}'", port_id)))?;
        let port = &self.ports[position];

        let mut missing = BTreeSet::new();
        let mut present = BTreeSet::new();
        let mut dependencies: BTreeMap<String, DependencyArtifact> = BTreeMap::new();

        for requirement in requirements_for(port, is_root) {
            let expression = ResolvableExpression::parse(&requirement.value, false);
            if expression.name.is_empty() {
                continue;
            }
            if self.implicit.contains(&expression.name) {
                present.insert(expression.name.clone());
                continue;
            }

            if let Some(provider) = self.index.find(&expression) {
                // A port may legitimately require one of its own sibling
                // packages (for example `REQUIRES_devel` on the base package).
                // Those are produced by the same job, so they are satisfied but
                // must not become a downloaded dependency.
                if provider.port_id.as_deref() == Some(port_id) {
                    present.insert(provider.revisioned_name());
                    continue;
                }

                let provider_present = self.is_present(&provider);
                if let Some(hpkg_name) = &provider.hpkg_name {
                    dependencies.insert(
                        provider.revisioned_name(),
                        DependencyArtifact {
                            versioned_name: provider.revisioned_name(),
                            hpkg_name: hpkg_name.clone(),
                            present: provider_present,
                        },
                    );
                }
                if provider_present {
                    present.insert(provider.revisioned_name());
                    continue;
                }
                if let Some(provider_port_id) = &provider.port_id {
                    let edge = DependencyEdge {
                        from: port_id.to_string(),
                        to: provider_port_id.clone(),
                        requirement: requirement.clone(),
                        provider: provider.revisioned_name(),
                    };
                    self.visit(provider_port_id, false, Some(edge), state, stack, resolved)?;
                    missing.insert(provider.revisioned_name());
                } else {
                    // A record without a port cannot be built.
                    return Err(Error::Resolution(format!(
                        "requirement '{}' of '{}' ({}) is not available and cannot be built",
                        expression,
                        port_id,
                        requirement.source()
                    )));
                }
            } else if self.is_available(&expression.name) {
                present.insert(expression.name.clone());
            } else {
                return Err(Error::Resolution(format!(
                    "requirement '{}' of '{}' ({}) could not be resolved",
                    expression,
                    port_id,
                    requirement.source()
                )));
            }
        }

        let produces = port
            .packages
            .iter()
            .map(PackageArtifact::from_package)
            .collect();

        resolved.push(BuildPlanItem {
            port_id: port.id(),
            port_name: port.name.clone(),
            version: port.version.clone(),
            revision: port.recipe().map(|recipe| recipe.revision).unwrap_or(1),
            category: port.category.clone(),
            recipe_path: port.recipe_path.clone(),
            produces,
            dependencies: dependencies.into_values().collect(),
            missing: missing.into_iter().collect(),
            present: present.into_iter().collect(),
        });

        state.insert(port_id.to_string(), VisitState::Done);
        stack.pop();
        Ok(())
    }

    fn is_present(&self, record: &PackageRecord) -> bool {
        if record.present {
            return true;
        }
        if self.available.contains(&record.revisioned_name()) {
            return true;
        }
        if let Some(hpkg) = &record.hpkg_name {
            if self.available.contains(hpkg) {
                return true;
            }
        }
        false
    }

    fn is_available(&self, name: &str) -> bool {
        self.available
            .iter()
            .any(|available| available == name || available.starts_with(&format!("{}-", name)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Done,
}

#[derive(Debug, Clone)]
struct VisitFrame {
    port_id: String,
    via: Option<DependencyEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RequirementKind {
    Requires,
    BuildRequires,
    BuildPrerequires,
    ScriptletPrerequisite,
}

impl fmt::Display for RequirementKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RequirementKind::Requires => "REQUIRES",
            RequirementKind::BuildRequires => "BUILD_REQUIRES",
            RequirementKind::BuildPrerequires => "BUILD_PREREQUIRES",
            RequirementKind::ScriptletPrerequisite => "scriptlet prerequirement",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Requirement {
    value: String,
    kind: RequirementKind,
    package: String,
}

impl Requirement {
    fn new(value: &str, kind: RequirementKind, package: &str) -> Self {
        Requirement {
            value: value.to_string(),
            kind,
            package: package.to_string(),
        }
    }

    fn source(&self) -> String {
        match self.kind {
            RequirementKind::ScriptletPrerequisite => self.kind.to_string(),
            _ => format!("{} of package '{}'", self.kind, self.package),
        }
    }
}

#[derive(Debug, Clone)]
struct AnalysisFrame {
    port_id: String,
    via: Option<AnalysisEdge>,
}

#[derive(Debug, Clone)]
struct AnalysisEdge {
    from: String,
    to: String,
    requirement: Requirement,
    provider: String,
    provider_package: String,
    provider_hpkg: Option<String>,
}

impl fmt::Display for AnalysisEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} requires '{}' ({}) -> {} (matched package '{}')",
            self.from,
            self.requirement.value,
            self.requirement.source(),
            self.to,
            self.provider
        )
    }
}

fn record_analysis_cycle(
    stack: &[AnalysisFrame],
    closing: &AnalysisEdge,
    port_id: &str,
    analysis: &mut DependencyAnalysis,
    seen_cycles: &mut BTreeSet<Vec<String>>,
) {
    let Some(cycle_start) = stack.iter().position(|frame| frame.port_id == port_id) else {
        return;
    };
    let cycle = &stack[cycle_start..];
    let mut ports: Vec<String> = cycle.iter().map(|frame| frame.port_id.clone()).collect();
    let key = canonical_cycle_key(&ports);
    if !seen_cycles.insert(key) {
        return;
    }
    ports.push(port_id.to_string());

    let mut edges = Vec::new();
    let mut candidates: Vec<CycleBreakCandidate> = Vec::new();
    let mut candidate_packages: BTreeSet<String> = BTreeSet::new();
    for frame in &cycle[1..] {
        if let Some(edge) = &frame.via {
            edges.push(edge.to_string());
            push_cycle_candidate(edge, &mut candidates, &mut candidate_packages);
        }
    }
    edges.push(closing.to_string());
    push_cycle_candidate(closing, &mut candidates, &mut candidate_packages);

    analysis.cycles.push(DependencyCycle {
        ports,
        edges,
        candidates,
    });
}

fn push_cycle_candidate(
    edge: &AnalysisEdge,
    candidates: &mut Vec<CycleBreakCandidate>,
    seen_packages: &mut BTreeSet<String>,
) {
    if !seen_packages.insert(edge.provider_package.clone()) {
        return;
    }
    candidates.push(CycleBreakCandidate {
        package: edge.provider_package.clone(),
        revisioned_name: edge.provider.clone(),
        hpkg_name: edge.provider_hpkg.clone(),
        satisfies: edge.requirement.value.clone(),
        required_by: edge.from.clone(),
    });
}

fn canonical_cycle_key(nodes: &[String]) -> Vec<String> {
    if nodes.is_empty() {
        return Vec::new();
    }
    let mut best: Option<Vec<String>> = None;
    for rotation in 0..nodes.len() {
        let candidate: Vec<String> = nodes[rotation..]
            .iter()
            .chain(nodes[..rotation].iter())
            .cloned()
            .collect();
        if best.as_ref().is_none_or(|current| candidate < *current) {
            best = Some(candidate);
        }
    }
    best.unwrap_or_default()
}

#[derive(Debug, Clone)]
struct DependencyEdge {
    from: String,
    to: String,
    requirement: Requirement,
    provider: String,
}

impl fmt::Display for DependencyEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} requires '{}' ({}) -> {} (matched package '{}')",
            self.from,
            self.requirement.value,
            self.requirement.source(),
            self.to,
            self.provider
        )
    }
}

fn format_cycle(stack: &[VisitFrame], via: Option<&DependencyEdge>, port_id: &str) -> String {
    let cycle_start = stack
        .iter()
        .position(|frame| frame.port_id == port_id)
        .unwrap_or(0);
    let cycle = &stack[cycle_start..];

    let mut chain = cycle
        .iter()
        .map(|frame| frame.port_id.as_str())
        .collect::<Vec<_>>()
        .join(" -> ");
    if !chain.is_empty() {
        chain.push_str(" -> ");
    }
    chain.push_str(port_id);

    let mut message = format!("circular dependency: {}", chain);
    let mut details = Vec::new();
    for frame in &cycle[1..] {
        if let Some(edge) = &frame.via {
            details.push(format!("  {}", edge));
        }
    }
    if let Some(edge) = via {
        details.push(format!("  {}", edge));
    }
    if !details.is_empty() {
        message.push('\n');
        message.push_str(&details.join("\n"));
    }
    message
}

fn requirements_for(port: &Port, is_root: bool) -> Vec<Requirement> {
    let mut requirements = Vec::new();
    let triple_name = if port.config.is_cross_build_repository && !port.name.contains("_cross_") {
        port.effective_target_architecture.triple_as_name()
    } else {
        None
    };
    for package in &port.packages {
        if package.is_source() {
            continue;
        }
        requirements.extend(
            package.keys.build_requires.iter().map(|value| {
                Requirement::new(value, RequirementKind::BuildRequires, &package.name)
            }),
        );
        requirements.extend(package.keys.build_prerequires.iter().map(|value| {
            Requirement::new(value, RequirementKind::BuildPrerequires, &package.name)
        }));
        if !is_root {
            requirements.extend(
                package
                    .keys
                    .requires
                    .iter()
                    .map(|value| Requirement::new(value, RequirementKind::Requires, &package.name)),
            );
        }
    }
    requirements.extend(
        scriptlets::scriptlet_prerequirements(triple_name.as_deref())
            .into_iter()
            .map(|value| Requirement::new(&value, RequirementKind::ScriptletPrerequisite, "")),
    );
    requirements.sort_by(|a, b| {
        a.value
            .cmp(&b.value)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.package.cmp(&b.package))
    });
    requirements.dedup_by(|a, b| a.value == b.value);
    requirements
}

/// Derive a versioned package name (`name-version`) from an `.hpkg` filename.
pub fn versioned_name_from_hpkg(filename: &str) -> Option<String> {
    let stem = filename.strip_suffix(".hpkg")?;
    let mut parts = stem.rsplitn(3, '-');
    let _architecture = parts.next()?;
    let revision = parts.next()?;
    if !revision.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let name_and_version = parts.next()?;
    Some(name_and_version.to_string())
}

/// Derive a revisioned package name (`name-version-revision`) from an `.hpkg`
/// filename.
pub fn revisioned_name_from_hpkg(filename: &str) -> Option<String> {
    let stem = filename.strip_suffix(".hpkg")?;
    let mut parts = stem.rsplitn(3, '-');
    let _architecture = parts.next()?;
    let revision = parts.next()?;
    if !revision.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let name_and_version = parts.next()?;
    Some(format!("{}-{}", name_and_version, revision))
}

/// Derive the packaging architecture from an `.hpkg` filename.
pub fn architecture_from_hpkg(filename: &str) -> Option<String> {
    let stem = filename.strip_suffix(".hpkg")?;
    let mut parts = stem.rsplitn(3, '-');
    let architecture = parts.next()?;
    let revision = parts.next()?;
    if architecture.is_empty() || !revision.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let name_and_version = parts.next()?;
    if name_and_version.is_empty() {
        return None;
    }
    Some(architecture.to_ascii_lowercase())
}

/// Collect records for packages already present in a package directory.
pub fn present_records(packages_dir: &std::path::Path) -> Vec<PackageRecord> {
    let mut records = Vec::new();
    let Ok(entries) = std::fs::read_dir(packages_dir) else {
        return records;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".DependencyInfo") {
            if let Ok(info) = DependencyInfo::read(&path) {
                records.push(PackageRecord::from_dependency_info(&info, true));
            }
        }
    }
    records
}

/// Parse an `.hpkg` natively using hpkg-rs.
///
/// This is used for system packages and for packages that were uploaded to the
/// buildmaster without a `.DependencyInfo` sidecar. The dependency metadata
/// lives in the package's `.PackageInfo` file, which is read directly without
/// spawning the Haiku `package` tool.
pub fn read_hpkg_record(path: &Path) -> Option<PackageRecord> {
    let package = hpkg::package::Package::load(path).ok()?;
    let package_info = package.read_file(".PackageInfo").ok()?;
    let text = std::str::from_utf8(package_info).ok()?;

    let mut name = None;
    let mut version = None;
    let mut architecture = None;
    let mut provides = Vec::new();
    let mut requires = Vec::new();
    let mut section: Option<&str> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(open) = line.strip_suffix('{') {
            section = Some(match open.trim() {
                "provides" => "provides",
                "requires" => "requires",
                _ => "other",
            });
            continue;
        }
        if line == "}" {
            section = None;
            continue;
        }
        match section {
            Some("provides") => provides.push(Resolvable::parse(line)),
            Some("requires") => requires.push(line.to_string()),
            Some(_) => {}
            None => {
                let mut parts = line.splitn(2, char::is_whitespace);
                let Some(key) = parts.next() else {
                    continue;
                };
                let value = parts.next().unwrap_or("").trim();
                let value = if value.len() >= 2
                    && ((value.starts_with('"') && value.ends_with('"'))
                        || (value.starts_with('\'') && value.ends_with('\'')))
                {
                    &value[1..value.len() - 1]
                } else {
                    value
                };
                match key {
                    "name" => name = Some(value.to_string()),
                    "version" => version = Some(value.to_string()),
                    "architecture" => architecture = Some(value.to_string()),
                    _ => {}
                }
            }
        }
    }

    let name = name.or_else(|| package.name.clone())?;
    let architecture = architecture
        .or_else(|| package.architecture.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let hpkg_name = path.file_name()?.to_string_lossy().to_string();
    let (version, revision) = split_version_revision(&version?);
    Some(PackageRecord {
        name,
        version,
        revision,
        architecture,
        provides,
        requires,
        build_requires: Vec::new(),
        build_prerequires: Vec::new(),
        test_requires: Vec::new(),
        hpkg_name: Some(hpkg_name),
        port_id: None,
        extension: None,
        present: true,
    })
}

/// The `package` tool reports the Haiku package version as `version-revision`.
fn split_version_revision(value: &str) -> (String, u32) {
    if let Some((base, revision)) = value.rsplit_once('-') {
        if !base.is_empty() && !revision.is_empty() && revision.chars().all(|c| c.is_ascii_digit())
        {
            if let Ok(revision) = revision.parse::<u32>() {
                return (base.to_string(), revision);
            }
        }
    }
    (value.to_string(), 1)
}

/// Sources that are based on a package (rather than a URL).
pub fn is_source_package_source(spec: &SourceSpec) -> bool {
    spec.uris
        .iter()
        .any(|uri| uri.to_ascii_lowercase().starts_with("pkg:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provide(value: &str) -> Resolvable {
        Resolvable::parse(value)
    }

    fn expression(value: &str) -> ResolvableExpression {
        ResolvableExpression::parse(value, false)
    }

    #[test]
    fn expression_matches_versions() {
        let lib = provide("lib:libfoo = 1.2.3");
        assert!(expression("lib:libfoo >= 1.0").matches_provide(&lib));
        assert!(expression("lib:libfoo >= 1.2.3").matches_provide(&lib));
        assert!(!expression("lib:libfoo >= 2.0").matches_provide(&lib));
        assert!(expression("lib:libfoo == 1.2.3").matches_provide(&lib));
        assert!(!expression("lib:libfoo == 1.2").matches_provide(&lib));
        assert!(expression("lib:libfoo").matches_provide(&lib));
        assert!(!expression("lib:libbar").matches_provide(&lib));
    }

    #[test]
    fn base_qualifier_is_recorded() {
        let expr = expression("foo == 1.0 base");
        assert!(expr.base);
        assert_eq!(expr.name, "foo");
    }

    #[test]
    fn versioned_name_from_hpkg_strips_revision_and_arch() {
        assert_eq!(
            versioned_name_from_hpkg("foo-1.2-3-x86_64.hpkg").as_deref(),
            Some("foo-1.2")
        );
        assert_eq!(
            versioned_name_from_hpkg("foo_bar-2.0-1-any.hpkg").as_deref(),
            Some("foo_bar-2.0")
        );
        assert_eq!(versioned_name_from_hpkg("not-a-package.txt"), None);
    }

    #[test]
    fn revisioned_name_from_hpkg_keeps_revision() {
        assert_eq!(
            revisioned_name_from_hpkg("foo-1.2-3-x86_64.hpkg").as_deref(),
            Some("foo-1.2-3")
        );
        assert_eq!(
            revisioned_name_from_hpkg("foo_bar-2.0-1-any.hpkg").as_deref(),
            Some("foo_bar-2.0-1")
        );
        assert_eq!(revisioned_name_from_hpkg("not-a-package.txt"), None);
    }

    #[test]
    fn architecture_from_hpkg_reads_suffix() {
        assert_eq!(
            architecture_from_hpkg("foo-1.2-3-x86_64.hpkg").as_deref(),
            Some("x86_64")
        );
        assert_eq!(
            architecture_from_hpkg("foo_bar-2.0-1-ANY.hpkg").as_deref(),
            Some("any")
        );
        assert_eq!(architecture_from_hpkg("not-a-package.txt"), None);
    }

    #[test]
    fn package_record_revisioned_name_includes_revision() {
        let record = PackageRecord {
            name: "foo".into(),
            version: "1.2".into(),
            revision: 3,
            architecture: "x86_64".into(),
            provides: vec![provide("foo = 1.2")],
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
            hpkg_name: Some("foo-1.2-3-x86_64.hpkg".into()),
            port_id: Some("foo-1.2".into()),
            extension: Some(String::new()),
            present: false,
        };
        assert_eq!(record.versioned_name(), "foo-1.2");
        assert_eq!(record.revisioned_name(), "foo-1.2-3");
    }

    #[test]
    fn old_revision_does_not_make_new_revision_present() {
        let mut record = PackageRecord {
            name: "foo".into(),
            version: "1.2".into(),
            revision: 2,
            architecture: "x86_64".into(),
            provides: vec![provide("foo = 1.2")],
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
            hpkg_name: Some("foo-1.2-2-x86_64.hpkg".into()),
            port_id: Some("foo-1.2".into()),
            extension: Some(String::new()),
            present: false,
        };

        let mut available = BTreeSet::new();
        available.insert("foo-1.2-1".to_string());
        available.insert("foo-1.2-1-x86_64.hpkg".to_string());
        let graph = BuildGraph {
            ports: &[],
            port_by_id: BTreeMap::new(),
            name_to_ids: BTreeMap::new(),
            index: ProvidesIndex::new(),
            available,
            implicit: BTreeSet::new(),
        };
        assert!(!graph.is_present(&record));

        record.hpkg_name = Some("foo-1.2-2-x86_64.hpkg".into());
        let mut available = BTreeSet::new();
        available.insert("foo-1.2-2".to_string());
        let graph = BuildGraph {
            ports: &[],
            port_by_id: BTreeMap::new(),
            name_to_ids: BTreeMap::new(),
            index: ProvidesIndex::new(),
            available,
            implicit: BTreeSet::new(),
        };
        assert!(graph.is_present(&record));
    }

    #[test]
    fn provides_index_prefers_present_packages() {
        let mut index = ProvidesIndex::new();
        let mut recipe = PackageRecord {
            name: "foo".into(),
            version: "1.0".into(),
            revision: 1,
            architecture: "x86_64".into(),
            provides: vec![provide("foo = 1.0")],
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
            hpkg_name: Some("foo-1.0-1-x86_64.hpkg".into()),
            port_id: Some("foo-1.0".into()),
            extension: Some(String::new()),
            present: false,
        };
        index.add(recipe.clone());
        recipe.present = true;
        recipe.hpkg_name = None;
        index.add(recipe);

        let found = index.find(&expression("foo >= 1.0")).unwrap();
        assert!(found.present);
    }

    #[test]
    fn build_plan_includes_synthesized_source_packages() {
        use crate::architecture::Arch;
        use crate::config::Config;
        use crate::platform::{Platform, PlatformKind};
        use crate::port::PortOptions;

        let temp = tempfile::tempdir().expect("tempdir");
        let tree = temp.path().join("tree");
        let port_dir = tree.join("dev-libs/foo");
        std::fs::create_dir_all(&port_dir).expect("create port dir");
        std::fs::write(
            port_dir.join("foo-1.0.recipe"),
            r#"
SUMMARY="Small example library package"
DESCRIPTION="Small example library package description"
HOMEPAGE="https://example.com/foo"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="1"
ARCHITECTURES="x86_64"
PROVIDES="foo = 1.0"
SOURCE_URI="https://example.com/foo-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#,
        )
        .expect("write recipe");

        let mut config = Config::for_builder(
            tree,
            temp.path().join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        config.create_source_packages = true;
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let mut port = Port::new(
            &config,
            &platform,
            PortOptions::default(),
            "foo",
            "1.0",
            "dev-libs",
            &port_dir,
            None,
            None,
        );
        port.parse().expect("parse recipe");

        let graph = BuildGraph::new(
            std::slice::from_ref(&port),
            Vec::new(),
            BTreeSet::new(),
            platform.implicit_provides(true),
        );
        let plan = graph.resolve(&["foo-1.0".to_string()]).expect("plan");

        assert!(plan[0]
            .produces
            .iter()
            .any(|artifact| artifact.name == "foo_source" && artifact.extension == "source"));
    }

    #[test]
    fn analyze_reports_cycles_and_break_candidates() {
        use crate::architecture::Arch;
        use crate::config::Config;
        use crate::platform::{Platform, PlatformKind};
        use crate::port::PortOptions;

        let temp = tempfile::tempdir().expect("tempdir");
        let tree = temp.path().join("tree");
        let a_dir = tree.join("dev-libs/a");
        let b_dir = tree.join("dev-libs/b");
        std::fs::create_dir_all(&a_dir).expect("create a dir");
        std::fs::create_dir_all(&b_dir).expect("create b dir");
        std::fs::write(
            a_dir.join("a-1.0.recipe"),
            r#"
SUMMARY="Example tool package alpha"
DESCRIPTION="Example tool package alpha description"
HOMEPAGE="https://example.com/a"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="1"
ARCHITECTURES="x86_64"
PROVIDES="
	a = 1.0
	cmd:afoo = 1.0
	"
BUILD_PREREQUIRES="cmd:bfoo"
SOURCE_URI="https://example.com/a-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#,
        )
        .expect("write a recipe");
        std::fs::write(
            b_dir.join("b-1.0.recipe"),
            r#"
SUMMARY="Example tool package beta"
DESCRIPTION="Example tool package beta description"
HOMEPAGE="https://example.com/b"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="1"
ARCHITECTURES="x86_64"
PROVIDES="
	b = 1.0
	cmd:bfoo = 1.0
	"
BUILD_PREREQUIRES="cmd:afoo"
SOURCE_URI="https://example.com/b-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#,
        )
        .expect("write b recipe");

        let config = Config::for_builder(
            tree,
            temp.path().join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let mut a = Port::new(
            &config,
            &platform,
            PortOptions::default(),
            "a",
            "1.0",
            "dev-libs",
            &a_dir,
            None,
            None,
        );
        a.parse().expect("parse a");
        let mut b = Port::new(
            &config,
            &platform,
            PortOptions::default(),
            "b",
            "1.0",
            "dev-libs",
            &b_dir,
            None,
            None,
        );
        b.parse().expect("parse b");

        let ports = vec![a, b];
        let graph = BuildGraph::new(
            &ports,
            Vec::new(),
            BTreeSet::new(),
            platform.implicit_provides(true),
        );
        let analysis = graph
            .analyze(&["a-1.0".to_string()])
            .expect("analyze graph");
        assert_eq!(analysis.cycles.len(), 1);
        let cycle = &analysis.cycles[0];
        assert_eq!(cycle.ports, vec!["a-1.0", "b-1.0", "a-1.0"]);
        assert_eq!(cycle.edges.len(), 2);
        let packages: BTreeSet<&str> = cycle
            .candidates
            .iter()
            .map(|candidate| candidate.package.as_str())
            .collect();
        assert!(packages.contains("a"));
        assert!(packages.contains("b"));
    }

    #[test]
    fn cycle_details_include_the_requirement_and_provider() {
        let a_to_b = DependencyEdge {
            from: "a-1.0".to_string(),
            to: "b-2.0".to_string(),
            requirement: Requirement::new("cmd:b", RequirementKind::BuildPrerequires, "a"),
            provider: "b-2.0-1".to_string(),
        };
        let b_to_a = DependencyEdge {
            from: "b-2.0".to_string(),
            to: "a-1.0".to_string(),
            requirement: Requirement::new("lib:liba", RequirementKind::Requires, "b"),
            provider: "a-1.0-1".to_string(),
        };
        let stack = vec![
            VisitFrame {
                port_id: "root-1.0".to_string(),
                via: None,
            },
            VisitFrame {
                port_id: "a-1.0".to_string(),
                via: Some(DependencyEdge {
                    from: "root-1.0".to_string(),
                    to: "a-1.0".to_string(),
                    requirement: Requirement::new("lib:liba", RequirementKind::Requires, "root"),
                    provider: "a-1.0-1".to_string(),
                }),
            },
            VisitFrame {
                port_id: "b-2.0".to_string(),
                via: Some(a_to_b),
            },
        ];
        let message = format_cycle(&stack, Some(&b_to_a), "a-1.0");
        assert_eq!(
            message,
            "circular dependency: a-1.0 -> b-2.0 -> a-1.0\n  \
             a-1.0 requires 'cmd:b' (BUILD_PREREQUIRES of package 'a') -> b-2.0 (matched package 'b-2.0-1')\n  \
             b-2.0 requires 'lib:liba' (REQUIRES of package 'b') -> a-1.0 (matched package 'a-1.0-1')"
        );
    }

    #[test]
    fn hpkg_metadata_is_read_natively_from_package_info() {
        use hpkg::hpkg_common::{ARCH_X86_64, B_HPKG_COMPRESSION_NONE};
        use hpkg::package_writer::PackageWriter;

        let temp = tempfile::tempdir().expect("tempdir");
        let hpkg = temp.path().join("automake-1.18.1-1-x86_64.hpkg");
        let mut writer = PackageWriter::new(&hpkg);
        writer
            .set_name("automake")
            .set_summary("A tool for generating Makefile.in")
            .set_architecture(ARCH_X86_64)
            .set_compression(B_HPKG_COMPRESSION_NONE);
        writer.add_file(
            ".PackageInfo",
            b"name\t\t\tautomake\n\
              version\t\t\t1.18.1-1\n\
              architecture\t\tx86_64\n\
              provides {\n\
              \tcmd:aclocal = 1.18.1 compat >= 1.13\n\
              }\n\
              requires {\n\
              \thaiku\n\
              }\n",
        );
        writer.finish().expect("write hpkg");

        let record = read_hpkg_record(&hpkg).expect("read package record");
        assert_eq!(record.name, "automake");
        assert_eq!(record.version, "1.18.1");
        assert_eq!(record.revision, 1);
        assert_eq!(record.architecture, "x86_64");
        assert!(record.present);
        assert!(record.matches(&expression("cmd:aclocal")));
        assert_eq!(record.requires, vec!["haiku".to_string()]);
        assert_eq!(
            record.hpkg_name.as_deref(),
            Some("automake-1.18.1-1-x86_64.hpkg")
        );
    }
}
