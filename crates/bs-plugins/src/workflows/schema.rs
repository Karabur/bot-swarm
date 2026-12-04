//! Declarative workflow schema (`.yaml` / `.toml`) and deterministic condition evaluator (`T5.3`, `FR-U8`).

use crate::error::{PluginError, Result};
use crate::registry::LaunchParamField;
use bs_proto::{DagStepStatus, DagStepView};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Default maximum loop iterations if omitted in workflow spec.
pub const DEFAULT_MAX_LOOP_ITERATIONS: u32 = 5;

/// Hard safety ceiling on loop iterations (`FR-U8`).
pub const HARD_MAX_LOOP_ITERATIONS: u32 = 25;

/// Hard ceiling on loop body passes in one run, over all loops (review-3 P11). Nested loops
/// multiply: an outer loop of 5 around an inner loop of 5 can run 5 + 25 passes.
pub const HARD_MAX_TOTAL_LOOP_PASSES: u32 = 100;

/// Loops may be nested at most this deep.
pub const MAX_LOOP_NESTING_DEPTH: usize = 3;

/// Default per-step timeout inside loops (seconds). It caps the timeout of every step in the
/// loop body.
pub const DEFAULT_STEP_TIMEOUT_SEC: u64 = 300;

/// Default timeout of an `agent_prompt` step (seconds).
pub const DEFAULT_AGENT_STEP_TIMEOUT_SEC: u64 = 30 * 60;

/// Default timeout of an `exec` step (seconds).
pub const DEFAULT_EXEC_STEP_TIMEOUT_SEC: u64 = 10 * 60;

/// Default timeout of a `git_commit` step (seconds).
pub const DEFAULT_GIT_STEP_TIMEOUT_SEC: u64 = 2 * 60;

/// Default time budget of a whole run (seconds of execution; time spent waiting for a human
/// approval does not count).
pub const DEFAULT_RUN_TIMEOUT_SEC: u64 = 4 * 60 * 60;

/// Upper limit for any step timeout and for the run time budget (seconds).
pub const HARD_MAX_RUN_TIMEOUT_SEC: u64 = 24 * 60 * 60;

fn default_max_loop_iterations() -> u32 {
    DEFAULT_MAX_LOOP_ITERATIONS
}

fn default_step_timeout_sec() -> u64 {
    DEFAULT_STEP_TIMEOUT_SEC
}

/// Deterministic boolean expression evaluated against workflow inputs, variables, and step outputs.
///
/// Zero arbitrary `eval` is ever executed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ConditionExpr {
    Equals {
        left: String,
        right: serde_json::Value,
    },
    NotEquals {
        left: String,
        right: serde_json::Value,
    },
    Contains {
        haystack: String,
        needle: String,
    },
    ExitCodeZero {
        step_id: String,
    },
    And {
        conditions: Vec<ConditionExpr>,
    },
    Or {
        conditions: Vec<ConditionExpr>,
    },
    Not {
        condition: Box<ConditionExpr>,
    },
}

/// Captured output from executing a single workflow step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepExecutionOutput {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub output: serde_json::Value,
    #[serde(default)]
    pub iteration: u32,
    #[serde(default = "default_step_status")]
    pub status: DagStepStatus,
}

impl Default for StepExecutionOutput {
    fn default() -> Self {
        Self {
            exit_code: None,
            stdout: None,
            stderr: None,
            output: serde_json::Value::Null,
            iteration: 0,
            status: DagStepStatus::Pending,
        }
    }
}

fn default_step_status() -> DagStepStatus {
    DagStepStatus::Pending
}

/// Deterministic evaluation context passed to [`ConditionExpr::evaluate`] and template rendering.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowEvalContext {
    #[serde(default)]
    pub inputs: serde_json::Value,
    #[serde(default)]
    pub vars: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub steps: BTreeMap<String, StepExecutionOutput>,
}

impl WorkflowEvalContext {
    /// Resolves a path like `steps.run_tests.exit_code`, `inputs.prompt`, or `vars.summary`
    /// (with or without `{{ ... }}` braces).
    pub fn resolve_value(&self, expr: &str) -> serde_json::Value {
        let trimmed = expr.trim();
        let key = trimmed
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .map(str::trim)
            .unwrap_or(trimmed);

        if let Some(rest) = key.strip_prefix("inputs.") {
            return lookup_json_path(&self.inputs, rest);
        }
        if let Some(rest) = key.strip_prefix("vars.") {
            let mut parts = rest.splitn(2, '.');
            if let Some(var_name) = parts.next() {
                if let Some(val) = self.vars.get(var_name) {
                    return match parts.next() {
                        Some(sub) => lookup_json_path(val, sub),
                        None => val.clone(),
                    };
                }
            }
            return serde_json::Value::Null;
        }
        if let Some(rest) = key.strip_prefix("steps.") {
            let mut parts = rest.splitn(2, '.');
            if let Some(step_id) = parts.next() {
                if let Some(step_out) = self.steps.get(step_id) {
                    return match parts.next() {
                        Some("exit_code") => step_out
                            .exit_code
                            .map(serde_json::Value::from)
                            .unwrap_or(serde_json::Value::Null),
                        Some("stdout") => step_out
                            .stdout
                            .as_deref()
                            .map(|s| serde_json::Value::String(s.to_owned()))
                            .unwrap_or(serde_json::Value::Null),
                        Some("stderr") => step_out
                            .stderr
                            .as_deref()
                            .map(|s| serde_json::Value::String(s.to_owned()))
                            .unwrap_or(serde_json::Value::Null),
                        Some("iteration") => serde_json::Value::from(step_out.iteration),
                        Some("status") => {
                            serde_json::to_value(step_out.status).unwrap_or(serde_json::Value::Null)
                        }
                        Some("output") => step_out.output.clone(),
                        Some(sub) if sub.starts_with("output.") => {
                            lookup_json_path(&step_out.output, &sub["output.".len()..])
                        }
                        Some(_) | None => step_out.output.clone(),
                    };
                }
            }
            return serde_json::Value::Null;
        }

        // Fallback: if `trimmed` was wrapped in `{{...}}` return Null, else literal string.
        if trimmed.starts_with("{{") && trimmed.ends_with("}}") {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(trimmed.to_owned())
        }
    }

    /// Renders `{{inputs.*}}`, `{{vars.*}}`, and `{{steps.*}}` placeholders in `template`.
    pub fn render_template(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            if let Some(end) = after_open.find("}}") {
                let expr = &after_open[..end];
                let val = self.resolve_value(&format!("{{{{{expr}}}}}"));
                match val {
                    serde_json::Value::Null => {}
                    serde_json::Value::String(s) => out.push_str(&s),
                    other => out.push_str(&other.to_string()),
                }
                rest = &after_open[end + 2..];
            } else {
                out.push_str(&rest[start..]);
                return out;
            }
        }
        out.push_str(rest);
        out
    }
}

fn lookup_json_path(root: &serde_json::Value, path: &str) -> serde_json::Value {
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        match cur {
            serde_json::Value::Object(map) => match map.get(seg) {
                Some(next) => cur = next,
                None => return serde_json::Value::Null,
            },
            serde_json::Value::Array(arr) => {
                let Ok(idx) = seg.parse::<usize>() else {
                    return serde_json::Value::Null;
                };
                match arr.get(idx) {
                    Some(next) => cur = next,
                    None => return serde_json::Value::Null,
                }
            }
            _ => return serde_json::Value::Null,
        }
    }
    cur.clone()
}

impl ConditionExpr {
    /// Deterministically evaluates this condition expression against `ctx`.
    pub fn evaluate(&self, ctx: &WorkflowEvalContext) -> bool {
        match self {
            Self::Equals { left, right } => &ctx.resolve_value(left) == right,
            Self::NotEquals { left, right } => &ctx.resolve_value(left) != right,
            Self::Contains { haystack, needle } => {
                let hay = match ctx.resolve_value(haystack) {
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Null => String::new(),
                    other => other.to_string(),
                };
                let ndl = if needle.contains("{{") {
                    ctx.render_template(needle)
                } else {
                    needle.clone()
                };
                hay.contains(&ndl)
            }
            Self::ExitCodeZero { step_id } => ctx
                .steps
                .get(step_id)
                .and_then(|s| s.exit_code)
                .is_some_and(|code| code == 0),
            Self::And { conditions } => conditions.iter().all(|c| c.evaluate(ctx)),
            Self::Or { conditions } => conditions.iter().any(|c| c.evaluate(ctx)),
            Self::Not { condition } => !condition.evaluate(ctx),
        }
    }
}

/// Declarative workflow step types (`T5.3`).
///
/// Recovery semantics (review-3 P2): a step whose start was recorded but whose result was
/// not (the executor stopped while it ran) is handled by kind:
/// - `agent_prompt` and `exec` are at-most-once by default: the run pauses for the user, who
///   approves a re-run or stops the workflow. `idempotent: true` lets the engine re-run them.
/// - `git_commit` is reconciled: when `HEAD` is still the commit the step started from, it
///   runs again; when `HEAD` is a new commit with the step's message on top of that commit,
///   the step is recorded as done; anything else pauses for the user.
/// - `condition`, `loop` and `human_approval` have no side effects and are evaluated again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkflowStepSpec {
    /// Invokes an Agent harness with a rendered prompt template.
    AgentPrompt {
        id: String,
        title: String,
        #[serde(default)]
        harness_or_bot: Option<String>,
        prompt_template: String,
        #[serde(default)]
        output_var: Option<String>,
        /// Running the turn twice is harmless, so an interrupted turn may run again.
        #[serde(default)]
        idempotent: bool,
        /// Seconds before the turn is cancelled (default
        /// [`DEFAULT_AGENT_STEP_TIMEOUT_SEC`]).
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// Runs a command inside the configured `SandboxRunner` (`nono` / fallback).
    Exec {
        id: String,
        title: String,
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        output_var: Option<String>,
        #[serde(default)]
        allow_nonzero: bool,
        /// Running the command twice is harmless, so an interrupted run may run again.
        #[serde(default)]
        idempotent: bool,
        /// Seconds before the process group is killed (default
        /// [`DEFAULT_EXEC_STEP_TIMEOUT_SEC`]).
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// Stages and commits changes inside the session's `TaskWorktree`.
    GitCommit {
        id: String,
        title: String,
        message_template: String,
        #[serde(default)]
        add_all_tracked: bool,
        /// Seconds before `git` is killed (default [`DEFAULT_GIT_STEP_TIMEOUT_SEC`]).
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// Branches deterministically using [`ConditionExpr`].
    Condition {
        id: String,
        #[serde(default)]
        title: Option<String>,
        expr: ConditionExpr,
        #[serde(default)]
        then_steps: Vec<WorkflowStepSpec>,
        #[serde(default)]
        else_steps: Vec<WorkflowStepSpec>,
    },
    /// Repeats `body` until `until_expr` becomes true or `max_iterations` is reached.
    Loop {
        id: String,
        #[serde(default)]
        title: Option<String>,
        until_expr: ConditionExpr,
        #[serde(default = "default_max_loop_iterations")]
        max_iterations: u32,
        #[serde(default = "default_step_timeout_sec")]
        step_timeout_sec: u64,
        body: Vec<WorkflowStepSpec>,
    },
    /// Pauses the workflow run in `WaitingInput` until a human approves.
    HumanApproval {
        id: String,
        #[serde(default)]
        title: Option<String>,
        prompt_template: String,
    },
}

impl WorkflowStepSpec {
    /// Returns the step's unique identifier.
    pub fn id(&self) -> &str {
        match self {
            Self::AgentPrompt { id, .. }
            | Self::Exec { id, .. }
            | Self::GitCommit { id, .. }
            | Self::Condition { id, .. }
            | Self::Loop { id, .. }
            | Self::HumanApproval { id, .. } => id,
        }
    }

    /// Timeout of a step that runs something (agent turn, command, git), with its default.
    /// `None` for control steps.
    pub fn timeout_sec(&self) -> Option<u64> {
        match self {
            Self::AgentPrompt { timeout_sec, .. } => {
                Some(timeout_sec.unwrap_or(DEFAULT_AGENT_STEP_TIMEOUT_SEC))
            }
            Self::Exec { timeout_sec, .. } => {
                Some(timeout_sec.unwrap_or(DEFAULT_EXEC_STEP_TIMEOUT_SEC))
            }
            Self::GitCommit { timeout_sec, .. } => {
                Some(timeout_sec.unwrap_or(DEFAULT_GIT_STEP_TIMEOUT_SEC))
            }
            Self::Condition { .. } | Self::Loop { .. } | Self::HumanApproval { .. } => None,
        }
    }

    /// Returns a human-readable step label for World Graph DAG views.
    pub fn label(&self) -> &str {
        match self {
            Self::AgentPrompt { title, .. }
            | Self::Exec { title, .. }
            | Self::GitCommit { title, .. } => title,
            Self::Condition { id, title, .. }
            | Self::Loop { id, title, .. }
            | Self::HumanApproval { id, title, .. } => title.as_deref().unwrap_or(id),
        }
    }
}

/// File format of a workflow definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowFormat {
    Yaml,
    Toml,
}

impl WorkflowFormat {
    /// The likely format of `raw`: TOML when its first line with content is a table header
    /// (`[...]`) or a `key = value` pair, YAML otherwise.
    pub fn guess(raw: &str) -> Self {
        let first = raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#') && l != &"---");
        let Some(line) = first else {
            return Self::Yaml;
        };
        if line.starts_with('[') {
            return Self::Toml;
        }
        let key_value = line.split_once('=').is_some_and(|(key, _)| {
            let key = key.trim();
            !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '"'))
        });
        if key_value && !line.contains(':') {
            Self::Toml
        } else {
            Self::Yaml
        }
    }

    /// File extension used when the definition is written (`yaml` or `toml`).
    pub fn extension(self) -> &'static str {
        match self {
            Self::Yaml => "yaml",
            Self::Toml => "toml",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Yaml => Self::Toml,
            Self::Toml => Self::Yaml,
        }
    }

    /// Parses without validating; the error is the parser's message.
    fn parse(self, raw: &str) -> std::result::Result<WorkflowSpec, String> {
        match self {
            Self::Yaml => serde_norway::from_str(raw).map_err(|e| e.to_string()),
            Self::Toml => toml::from_str(raw).map_err(|e| e.to_string().trim().to_owned()),
        }
    }
}

/// Complete declarative workflow definition stored as `.yaml` or `.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub inputs: Vec<LaunchParamField>,
    #[serde(default = "default_max_loop_iterations")]
    pub max_loop_iterations: u32,
    /// Time budget of the whole run in seconds of execution (default
    /// [`DEFAULT_RUN_TIMEOUT_SEC`]); waiting for a human approval does not count.
    #[serde(default)]
    pub run_timeout_sec: Option<u64>,
    pub steps: Vec<WorkflowStepSpec>,
}

impl WorkflowSpec {
    /// Parses a YAML workflow definition and validates it.
    pub fn from_yaml(raw: &str) -> Result<Self> {
        let spec: Self = serde_norway::from_str(raw)?;
        spec.validate()?;
        Ok(spec)
    }

    /// Parses a TOML workflow definition and validates it.
    pub fn from_toml(raw: &str) -> Result<Self> {
        let spec: Self = toml::from_str(raw)?;
        spec.validate()?;
        Ok(spec)
    }

    /// Parses either YAML or TOML workflow content and validates it.
    pub fn parse_yaml_or_toml(raw: &str) -> Result<Self> {
        Self::parse_detect(raw).map(|(spec, _)| spec)
    }

    /// Parses YAML or TOML workflow content, validates it, and says which format it was.
    ///
    /// The likely format is tried first ([`WorkflowFormat::guess`]). When neither parser
    /// accepts the text, the error names the error of both parsers, so a TOML author does not
    /// get only a YAML error (and the other way round).
    pub fn parse_detect(raw: &str) -> Result<(Self, WorkflowFormat)> {
        let first = WorkflowFormat::guess(raw);
        let second = first.other();
        let errors = match first.parse(raw) {
            Ok(spec) => return spec.validate().map(|()| (spec, first)),
            Err(first_err) => match second.parse(raw) {
                Ok(spec) => return spec.validate().map(|()| (spec, second)),
                Err(second_err) => (first_err, second_err),
            },
        };
        Err(PluginError::WorkflowSchema(format!(
            "the spec does not parse as a workflow. It looks like {}: {}. As {}: {}",
            first.name(),
            errors.0,
            second.name(),
            errors.1
        )))
    }

    /// Loads and validates a `.yaml`, `.yml`, or `.toml` workflow file from disk.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        match path.extension().and_then(|e| e.to_str()) {
            Some("toml") => Self::from_toml(&raw),
            Some("yaml") | Some("yml") => Self::from_yaml(&raw),
            _ => Self::parse_yaml_or_toml(&raw),
        }
    }

    /// Time budget of the whole run, in seconds.
    pub fn run_timeout_sec(&self) -> u64 {
        self.run_timeout_sec.unwrap_or(DEFAULT_RUN_TIMEOUT_SEC)
    }

    /// Validates workflow ID, loop iteration caps, timeouts, and step ID uniqueness.
    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty()
            || self.id.contains("..")
            || self.id.contains('/')
            || self.id.contains('\\')
        {
            return Err(PluginError::WorkflowSchema(format!(
                "invalid workflow id `{}`",
                self.id
            )));
        }
        if self.name.trim().is_empty() {
            return Err(PluginError::WorkflowSchema(
                "workflow name cannot be empty".to_owned(),
            ));
        }
        if self.max_loop_iterations == 0 || self.max_loop_iterations > HARD_MAX_LOOP_ITERATIONS {
            return Err(PluginError::WorkflowSchema(format!(
                "max_loop_iterations must be between 1 and {HARD_MAX_LOOP_ITERATIONS}"
            )));
        }
        if self.steps.is_empty() {
            return Err(PluginError::WorkflowSchema(
                "workflow must declare at least one step".to_owned(),
            ));
        }
        check_timeout("run_timeout_sec", self.run_timeout_sec)?;

        let mut seen_ids = HashSet::new();
        validate_steps_recursive(&self.steps, self.max_loop_iterations, &mut seen_ids)?;

        // Run-wide loop budget, checked against the worst case (review-3 P11).
        let depth = loop_depth(&self.steps);
        if depth > MAX_LOOP_NESTING_DEPTH {
            return Err(PluginError::WorkflowSchema(format!(
                "loops are nested {depth} deep; at most {MAX_LOOP_NESTING_DEPTH} is allowed"
            )));
        }
        let passes = self.worst_case_loop_passes();
        if passes > u64::from(HARD_MAX_TOTAL_LOOP_PASSES) {
            return Err(PluginError::WorkflowSchema(format!(
                "the loops of this workflow can run up to {passes} passes in one run (nested \
                 loops multiply); at most {HARD_MAX_TOTAL_LOOP_PASSES} are allowed"
            )));
        }
        Ok(())
    }

    /// The most loop body passes one run can make: every loop at its limit, nested loops
    /// multiplied, the longer branch of each condition.
    pub fn worst_case_loop_passes(&self) -> u64 {
        worst_case_passes(&self.steps, 1, self.max_loop_iterations)
    }

    /// Projects this workflow specification and current step states into [`DagStepView`] entries
    /// for `WorldSession::dag_steps`.
    pub fn to_dag_steps(
        &self,
        step_states: &BTreeMap<String, StepExecutionOutput>,
    ) -> Vec<DagStepView> {
        let mut views = Vec::new();
        collect_dag_views(&self.steps, None, step_states, &mut views);
        views
    }
}

fn validate_steps_recursive(
    steps: &[WorkflowStepSpec],
    workflow_loop_cap: u32,
    seen_ids: &mut HashSet<String>,
) -> Result<()> {
    for step in steps {
        let id = step.id();
        if id.trim().is_empty() {
            return Err(PluginError::WorkflowSchema(
                "workflow step id cannot be empty".to_owned(),
            ));
        }
        if !seen_ids.insert(id.to_owned()) {
            return Err(PluginError::WorkflowSchema(format!(
                "duplicate workflow step id `{id}`"
            )));
        }
        if let WorkflowStepSpec::AgentPrompt { timeout_sec, .. }
        | WorkflowStepSpec::Exec { timeout_sec, .. }
        | WorkflowStepSpec::GitCommit { timeout_sec, .. } = step
        {
            check_timeout(&format!("step `{id}` timeout_sec"), *timeout_sec)?;
        }
        match step {
            WorkflowStepSpec::Condition {
                then_steps,
                else_steps,
                ..
            } => {
                validate_steps_recursive(then_steps, workflow_loop_cap, seen_ids)?;
                validate_steps_recursive(else_steps, workflow_loop_cap, seen_ids)?;
            }
            WorkflowStepSpec::Loop {
                id,
                max_iterations,
                step_timeout_sec,
                body,
                ..
            } => {
                if *max_iterations == 0 || *max_iterations > HARD_MAX_LOOP_ITERATIONS {
                    return Err(PluginError::WorkflowSchema(format!(
                        "loop `{id}` max_iterations ({max_iterations}) must be in 1..={HARD_MAX_LOOP_ITERATIONS}"
                    )));
                }
                if *max_iterations > workflow_loop_cap {
                    return Err(PluginError::WorkflowSchema(format!(
                        "loop `{id}` max_iterations ({max_iterations}) exceeds workflow max_loop_iterations ({workflow_loop_cap})"
                    )));
                }
                check_timeout(
                    &format!("loop `{id}` step_timeout_sec"),
                    Some(*step_timeout_sec),
                )?;
                if body.is_empty() {
                    return Err(PluginError::WorkflowSchema(format!(
                        "loop `{id}` body cannot be empty"
                    )));
                }
                validate_steps_recursive(body, workflow_loop_cap, seen_ids)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// A timeout must be in `1..=HARD_MAX_RUN_TIMEOUT_SEC` seconds.
fn check_timeout(what: &str, value: Option<u64>) -> Result<()> {
    match value {
        Some(v) if v == 0 || v > HARD_MAX_RUN_TIMEOUT_SEC => Err(PluginError::WorkflowSchema(
            format!("{what} ({v}) must be in 1..={HARD_MAX_RUN_TIMEOUT_SEC}"),
        )),
        _ => Ok(()),
    }
}

fn loop_depth(steps: &[WorkflowStepSpec]) -> usize {
    steps
        .iter()
        .map(|step| match step {
            WorkflowStepSpec::Loop { body, .. } => 1 + loop_depth(body),
            WorkflowStepSpec::Condition {
                then_steps,
                else_steps,
                ..
            } => loop_depth(then_steps).max(loop_depth(else_steps)),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// Worst-case loop passes of `steps` when they run `runs` times.
fn worst_case_passes(steps: &[WorkflowStepSpec], runs: u64, workflow_cap: u32) -> u64 {
    steps.iter().fold(0u64, |total, step| {
        let here = match step {
            WorkflowStepSpec::Loop {
                max_iterations,
                body,
                ..
            } => {
                let limit = (*max_iterations)
                    .min(workflow_cap)
                    .min(HARD_MAX_LOOP_ITERATIONS);
                let passes = runs.saturating_mul(u64::from(limit));
                passes.saturating_add(worst_case_passes(body, passes, workflow_cap))
            }
            WorkflowStepSpec::Condition {
                then_steps,
                else_steps,
                ..
            } => worst_case_passes(then_steps, runs, workflow_cap).max(worst_case_passes(
                else_steps,
                runs,
                workflow_cap,
            )),
            _ => 0,
        };
        total.saturating_add(here)
    })
}

fn collect_dag_views(
    steps: &[WorkflowStepSpec],
    mut prev_id: Option<String>,
    step_states: &BTreeMap<String, StepExecutionOutput>,
    out: &mut Vec<DagStepView>,
) -> Option<String> {
    for step in steps {
        let state = step_states.get(step.id());
        let depends_on = prev_id.clone().into_iter().collect();
        out.push(DagStepView {
            step_id: step.id().to_owned(),
            label: step.label().to_owned(),
            status: state.map_or(DagStepStatus::Pending, |s| s.status),
            depends_on,
            iteration: state.map_or(0, |s| s.iteration),
        });
        prev_id = Some(step.id().to_owned());

        match step {
            WorkflowStepSpec::Condition {
                then_steps,
                else_steps,
                ..
            } => {
                collect_dag_views(then_steps, prev_id.clone(), step_states, out);
                collect_dag_views(else_steps, prev_id.clone(), step_states, out);
            }
            WorkflowStepSpec::Loop { body, .. } => {
                collect_dag_views(body, prev_id.clone(), step_states, out);
            }
            _ => {}
        }
    }
    prev_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn parses_yaml_and_toml_and_evaluates_conditions() -> Result<()> {
        let yaml = r#"
id: fix-and-test
name: Fix and Test
description: Runs implementation, retries tests, and commits.
max_loop_iterations: 5
steps:
  - type: agent_prompt
    id: implement
    title: Implement fix
    prompt_template: "Fix {{inputs.issue}}"
    output_var: summary
  - type: loop
    id: test_loop
    until_expr:
      op: exit_code_zero
      step_id: run_tests
    max_iterations: 3
    step_timeout_sec: 60
    body:
      - type: exec
        id: run_tests
        title: Run tests
        program: cargo
        args: ["test"]
        allow_nonzero: true
  - type: git_commit
    id: commit
    title: Commit fix
    message_template: "fix: {{vars.summary}}"
    add_all_tracked: true
"#;
        let spec = WorkflowSpec::from_yaml(yaml)?;
        assert_eq!(spec.id, "fix-and-test");
        assert_eq!(spec.steps.len(), 3);

        let mut ctx = WorkflowEvalContext {
            inputs: serde_json::json!({ "issue": "tax rounding" }),
            vars: BTreeMap::from([(
                "summary".to_owned(),
                serde_json::Value::String("rounded cents".to_owned()),
            )]),
            steps: BTreeMap::from([(
                "run_tests".to_owned(),
                StepExecutionOutput {
                    exit_code: Some(1),
                    stdout: Some("1 failed".to_owned()),
                    stderr: None,
                    output: serde_json::json!({ "exit_code": 1 }),
                    iteration: 1,
                    status: DagStepStatus::Completed,
                },
            )]),
        };

        assert_eq!(
            ctx.render_template("Fix {{inputs.issue}}"),
            "Fix tax rounding"
        );
        assert!(!ConditionExpr::ExitCodeZero {
            step_id: "run_tests".to_owned(),
        }
        .evaluate(&ctx));

        ctx.steps
            .get_mut("run_tests")
            .expect("present in test")
            .exit_code = Some(0);
        assert!(ConditionExpr::ExitCodeZero {
            step_id: "run_tests".to_owned(),
        }
        .evaluate(&ctx));
        assert!(ConditionExpr::Equals {
            left: "{{steps.run_tests.exit_code}}".to_owned(),
            right: serde_json::json!(0),
        }
        .evaluate(&ctx));

        // TOML equivalent parses identically
        let toml_str = r#"
id = "quick-check"
name = "Quick Check"
max_loop_iterations = 5

[[steps]]
type = "exec"
id = "echo_step"
title = "Echo"
program = "echo"
args = ["ok"]
"#;
        let toml_spec = WorkflowSpec::from_toml(toml_str)?;
        assert_eq!(toml_spec.id, "quick-check");
        Ok(())
    }

    #[test]
    fn timeouts_have_defaults_and_limits() -> Result<()> {
        let spec = WorkflowSpec::from_yaml(
            r#"
id: t
name: T
steps:
  - type: exec
    id: build
    title: Build
    program: make
    timeout_sec: 30
  - type: agent_prompt
    id: ask
    title: Ask
    prompt_template: hi
"#,
        )?;
        assert_eq!(spec.steps[0].timeout_sec(), Some(30));
        assert_eq!(
            spec.steps[1].timeout_sec(),
            Some(DEFAULT_AGENT_STEP_TIMEOUT_SEC)
        );
        assert_eq!(spec.run_timeout_sec(), DEFAULT_RUN_TIMEOUT_SEC);
        for bad in [
            "id: t\nname: T\nrun_timeout_sec: 0\nsteps:\n  - {type: exec, id: a, title: A, program: x}\n",
            "id: t\nname: T\nsteps:\n  - {type: exec, id: a, title: A, program: x, timeout_sec: 0}\n",
            "id: t\nname: T\nsteps:\n  - {type: exec, id: a, title: A, program: x, timeout_sec: 999999}\n",
        ] {
            assert!(
                matches!(WorkflowSpec::from_yaml(bad), Err(PluginError::WorkflowSchema(_))),
                "{bad}"
            );
        }
        Ok(())
    }

    fn nested_loops(limits: &[u32]) -> String {
        let mut body = "[{type: exec, id: leaf, title: Leaf, program: echo}]".to_owned();
        for (i, limit) in limits.iter().enumerate().rev() {
            body = format!(
                "[{{type: loop, id: l{i}, until_expr: {{op: equals, left: a, right: b}}, max_iterations: {limit}, body: {body}}}]"
            );
        }
        format!("id: n\nname: N\nmax_loop_iterations: 25\nsteps: {body}\n")
    }

    #[test]
    fn nested_loops_are_checked_against_a_run_wide_budget() -> Result<()> {
        // 5 + 25 passes: fine.
        let ok = WorkflowSpec::from_yaml(&nested_loops(&[5, 5]))?;
        assert_eq!(ok.worst_case_loop_passes(), 30);
        // 10 + 100 passes, and 25 + 625 + 15,625: over the budget.
        for limits in [&[10, 10][..], &[25, 25, 25][..]] {
            let err = WorkflowSpec::from_yaml(&nested_loops(limits));
            assert!(
                matches!(&err, Err(PluginError::WorkflowSchema(m)) if m.contains("passes")),
                "{limits:?}: {err:?}"
            );
        }
        // Four levels of nesting are refused even when small.
        let err = WorkflowSpec::from_yaml(&nested_loops(&[1, 1, 1, 1]));
        assert!(
            matches!(&err, Err(PluginError::WorkflowSchema(m)) if m.contains("nested")),
            "{err:?}"
        );
        Ok(())
    }

    #[test]
    fn format_is_detected_and_both_parser_errors_are_reported() -> Result<()> {
        let toml_spec = "# comment\nid = \"t\"\nname = \"T\"\n\n[[steps]]\ntype = \"exec\"\nid = \"a\"\ntitle = \"A\"\nprogram = \"echo\"\n";
        let (spec, format) = WorkflowSpec::parse_detect(toml_spec)?;
        assert_eq!((spec.id.as_str(), format), ("t", WorkflowFormat::Toml));
        let yaml_spec =
            "id: t\nname: T\nsteps:\n  - {type: exec, id: a, title: A, program: echo}\n";
        let (_, format) = WorkflowSpec::parse_detect(yaml_spec)?;
        assert_eq!(format, WorkflowFormat::Yaml);

        // Broken TOML: the TOML error comes first, and the YAML one is there too.
        let broken_toml = "id = \"t\"\nname = \"T\"\n[[steps]]\ntype = \"exec\"\nid = \n";
        let err = WorkflowSpec::parse_detect(broken_toml)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("looks like TOML"), "{err}");
        assert!(err.contains("As YAML"), "{err}");

        // Broken YAML: the YAML error comes first.
        let broken_yaml = "id: t\nname: T\nsteps:\n  - type: exec\n    id: [unclosed\n";
        let err = WorkflowSpec::parse_detect(broken_yaml)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("looks like YAML"), "{err}");
        assert!(err.contains("As TOML"), "{err}");

        // A valid parse that fails validation reports the validation error.
        let invalid = "id: t\nname: T\nsteps: []\n";
        let err = WorkflowSpec::parse_detect(invalid)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("at least one step"), "{err}");
        Ok(())
    }

    #[test]
    fn rejects_loop_exceeding_hard_cap() {
        let yaml = r#"
id: infinite-risk
name: Infinite Risk
max_loop_iterations: 30
steps:
  - type: exec
    id: noop
    title: Noop
    program: echo
"#;
        let err = WorkflowSpec::from_yaml(yaml);
        assert!(matches!(err, Err(PluginError::WorkflowSchema(_))));
    }
}
