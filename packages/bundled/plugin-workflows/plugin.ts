interface WorkflowCatalogSummary {
    id: string;
    name: string;
    stepCount: number;
}

function summarizeWorkflow(id: string, name: string, steps: Array<{ id: string }>): WorkflowCatalogSummary {
    return {
        id: id,
        name: name,
        stepCount: steps.length,
    };
}

function clampLoopIterations(requested: number): number {
    const cap: number = 25;
    if (requested < 1) return 1;
    if (requested > cap) return cap;
    return requested;
}

bs_kv_set("plugin_workflows_ready", true);
