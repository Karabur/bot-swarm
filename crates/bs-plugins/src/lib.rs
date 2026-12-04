//! QuickJS plugin sandbox, TypeScript stripper, WinterCG shim, workflows engine,
//! 3-layer overlay, snapshots, 3-way merge reconciliation, and zero-Git upstream PR client.

pub mod error;
pub mod importer;
pub mod manifest;
pub mod overlay;
pub mod qjs_runtime;
pub mod reconcile;
pub mod registry;
pub mod sandbox_ext;
pub mod sanitizer;
pub mod snapshots;
pub mod ts_strip;
pub mod upstream_pr;
pub mod workflows;

pub use error::{PluginError, Result};
pub use importer::{
    clone_git_package, export_zip, extract_zip_bytes_safely, import_zip, validate_git_ref,
    validate_git_source, validate_zip_entry_name, zip_dir_to_bytes, ZipLimits, GIT_IMPORT_TIMEOUT,
    MAX_GIT_PACKAGE_BYTES, MAX_ZIP_ARCHIVE_BYTES, MAX_ZIP_ENTRIES, MAX_ZIP_ENTRY_BYTES,
    MAX_ZIP_UNCOMPRESSED_BYTES,
};
pub use manifest::{
    validate_package_id, ExtensionKind, ExtensionManifest, ExtensionPermissions, PermissionDelta,
    SandboxCeilingSpec, SandboxContributeSpec, SandboxDetectSpec, SandboxFsRuleSpec,
    SandboxHttpRouteSpec, SettingFieldSchema, SettingFieldType, WindowConfig,
    SUPPORTED_API_VERSION,
};
pub use overlay::{
    compute_dir_tree_hash, compute_upstream_content_hash, OverlayResolver, OverlayScan,
    PackageLayer, PackageScanError, ResolvedPackage,
};
pub use qjs_runtime::{
    namespaced_tool_name, plugin_entry_file, plugin_tool_prefix, run_package_verification,
    PackageVerificationResult, PluginHostDeps, PluginLoadReport, PluginRuntime,
    PluginRuntimeConfig, PluginSecretLeaser, SecretLeaseFuture, DEFAULT_EXECUTION_BUDGET_MS,
    DEFAULT_MEMORY_LIMIT_BYTES, MAX_PENDING_TIMERS,
};
pub use reconcile::{
    check_upgrade_status, preview_three_way_merge, retire_local_override, FileMergeResult,
    ThreeWayMergePreview, UpgradeStatus,
};
pub use registry::{
    CatalogDescriptor, CatalogItem, CatalogPrincipal, CatalogSpec, ContextConnectorSpec,
    ExtensionRegistry, IntegrationTriggerSpec, LaunchParamField, LaunchParamFieldType,
    PluginAgentToolSpec,
};
pub use sandbox_ext::{load_sandbox_extensions, PackageSandboxExtension, SANDBOX_EXTENSION_SCRIPT};
pub use sanitizer::{DiffSanitizer, RedactionFinding, RedactionKind};
pub use snapshots::PackageSnapshotManager;
pub use ts_strip::strip_typescript;
pub use upstream_pr::{
    DeviceFlowStartResponse, DeviceTokenPollResult, GitHubPrClient, UpstreamPrRequest,
    UpstreamPrResult,
};
pub use workflows::{
    define_workflow_in_dir, delete_workflow_in_dir, find_workflow_in_dirs, list_workflows_in_dirs,
    locate_workflow_file, read_workflow_source_in_dirs, register_workflows_catalog,
    scan_workflows_in_dirs, ConditionExpr, StepExecutionOutput, WorkflowEngine,
    WorkflowEvalContext, WorkflowEvent, WorkflowExecContext, WorkflowFormat, WorkflowJournal,
    WorkflowLoadError, WorkflowRunOutcome, WorkflowRunState, WorkflowRunStatus, WorkflowScanReport,
    WorkflowSpec, WorkflowStepSpec, DEFAULT_MAX_LOOP_ITERATIONS, DEFAULT_RUN_LEASE_TTL,
    DEFAULT_STEP_TIMEOUT_SEC, HARD_MAX_LOOP_ITERATIONS, HARD_MAX_TOTAL_LOOP_PASSES,
};
