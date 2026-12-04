//! Built-in deterministic workflows schema, durable SQLite journal, and execution engine (`T5.3`).

pub mod engine;
pub mod journal;
pub mod schema;

pub use engine::{
    define_workflow_in_dir, delete_workflow_in_dir, find_workflow_in_dirs, list_workflows_in_dirs,
    locate_workflow_file, read_workflow_source_in_dirs, register_workflows_catalog,
    scan_workflows_in_dirs, WorkflowEngine, WorkflowEvent, WorkflowExecContext, WorkflowLoadError,
    WorkflowRunOutcome, WorkflowScanReport, DEFAULT_RUN_LEASE_TTL,
};
pub use journal::{
    approval_key, ApprovalDecision, LeaseAttempt, RunLease, StepCheckpoints, WaitingStep,
    WorkflowJournal, WorkflowRunState, WorkflowRunStatus,
};
pub use schema::{
    ConditionExpr, StepExecutionOutput, WorkflowEvalContext, WorkflowFormat, WorkflowSpec,
    WorkflowStepSpec, DEFAULT_MAX_LOOP_ITERATIONS, DEFAULT_STEP_TIMEOUT_SEC,
    HARD_MAX_LOOP_ITERATIONS, HARD_MAX_TOTAL_LOOP_PASSES,
};
