import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  ProjectFilesView,
  ProjectList,
  resolveRelativeFileUri,
  type ProjectFileContentView,
  type ProjectFilesListView,
  type ProjectFilesMountsView,
  type RecentFileView,
} from "../src/index.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";

const SAMPLE_MOUNTS: ProjectFilesMountsView = {
  project_id: "proj_acme",
  mounts: [
    {
      mount_id: "local_dir",
      kind: "local_dir",
      label: "Product Docs",
      detail: "/Users/ant/work/acme-docs",
      writable: false,
      remote: false,
      root_path: "/Users/ant/work/acme-docs",
    },
    {
      mount_id: "google_drive",
      kind: "google_drive",
      label: "Google Drive",
      detail: "folder_abc",
      writable: false,
      remote: true,
      root_path: null,
    },
    {
      mount_id: "project_context",
      kind: "local_dir",
      label: "Shared Notes",
      detail: "Project context notes",
      writable: true,
      remote: false,
      root_path: null,
    },
  ],
  notices: [],
  pending_config_trust: false,
};

const ROOT_DOCS_LIST: ProjectFilesListView = {
  project_id: "proj_acme",
  mount_id: "local_dir",
  subpath: "",
  items: [
    {
      mount_id: "local_dir",
      uri: "local://local_dir/specs",
      name: "specs",
      rel_path: "specs",
      insert_path: "/Users/ant/work/acme-docs/specs",
      is_dir: true,
      size_bytes: null,
      modified_ms: null,
    },
    {
      mount_id: "local_dir",
      uri: "local://local_dir/README.md",
      name: "README.md",
      rel_path: "README.md",
      insert_path: "/Users/ant/work/acme-docs/README.md",
      is_dir: false,
      size_bytes: 512,
      modified_ms: 1_700_000_000_000,
    },
  ],
};

const SPECS_LIST: ProjectFilesListView = {
  project_id: "proj_acme",
  mount_id: "local_dir",
  subpath: "specs",
  items: [
    {
      mount_id: "local_dir",
      uri: "local://local_dir/specs/billing.md",
      name: "billing.md",
      rel_path: "specs/billing.md",
      insert_path: "/Users/ant/work/acme-docs/specs/billing.md",
      is_dir: false,
      size_bytes: 1024,
      modified_ms: 1_700_000_000_000,
    },
  ],
};

const README_FILE: ProjectFileContentView = {
  project_id: "proj_acme",
  mount_id: "local_dir",
  mount_kind: "local_dir",
  mount_label: "Product Docs",
  uri: "local://local_dir/README.md",
  name: "README.md",
  display_path: "README.md",
  insert_path: "/Users/ant/work/acme-docs/README.md",
  writable: false,
  mime_type: "text/markdown",
  content_kind: "markdown",
  content: "# Acme Product Docs\n\nSee [Billing Spec](./specs/billing.md).\n",
  data_url: null,
  size_bytes: 59,
  total_lines: 3,
  truncated: false,
};

const BILLING_FILE: ProjectFileContentView = {
  ...README_FILE,
  uri: "local://local_dir/specs/billing.md",
  name: "billing.md",
  display_path: "specs/billing.md",
  insert_path: "/Users/ant/work/acme-docs/specs/billing.md",
  content: "# Billing Spec\n\nHalf-even rounding.\n",
};

const SAMPLE_RECENT: RecentFileView[] = [
  {
    project_id: "proj_acme",
    mount_id: "local_dir",
    mount_kind: "local_dir",
    uri: "local://local_dir/README.md",
    name: "README.md",
    display_path: "README.md",
    insert_path: "/Users/ant/work/acme-docs/README.md",
    opened_at_ms: Date.now() - 60_000,
  },
];

function wireFilesSdk(sdk: TestSdk = createTestSdk()): TestSdk {
  sdk.transport.onInvoke("project_files_mounts", () => SAMPLE_MOUNTS);
  sdk.transport.onInvoke("project_files_list", (args) => {
    if (args?.mount_id === "local_dir" && args?.subpath === "specs") return SPECS_LIST;
    if (args?.mount_id === "local_dir") return ROOT_DOCS_LIST;
    if (args?.mount_id === "google_drive") {
      return {
        project_id: "proj_acme",
        mount_id: "google_drive",
        subpath: "",
        items: [
          {
            mount_id: "google_drive",
            uri: "gdrive://doc_1",
            name: "Q4 Strategy",
            rel_path: "doc_1",
            insert_path: "gdrive://doc_1",
            is_dir: false,
            size_bytes: null,
            modified_ms: null,
          },
        ],
      };
    }
    return { project_id: "proj_acme", mount_id: String(args?.mount_id ?? ""), subpath: "", items: [] };
  });
  sdk.transport.onInvoke("project_files_read", (args) =>
    args?.uri === "local://local_dir/specs/billing.md" ? BILLING_FILE : README_FILE,
  );
  sdk.transport.onInvoke("project_files_recent", () => SAMPLE_RECENT);
  sdk.transport.onInvoke("project_files_record_recent", () => undefined);
  sdk.transport.onInvoke("project_files_search", (args) => ({
    project_id: "proj_acme",
    hits: [
      {
        mount_id: "local_dir",
        mount_kind: "local_dir",
        mount_label: "Product Docs",
        uri: "local://local_dir/specs/billing.md",
        name: "billing.md",
        display_path: "specs/billing.md",
        insert_path: "/Users/ant/work/acme-docs/specs/billing.md",
        snippet: "Half-even rounding.",
        score: 60,
      },
    ],
    errors: [],
    skipped_remote: !args?.include_remote,
  }));
  return sdk;
}

describe("resolveRelativeFileUri", () => {
  it("resolves sibling and parent links inside a mount and rejects root escapes", () => {
    expect(
      resolveRelativeFileUri("local://local_dir/docs/arch.md", "local_dir", "./ux-rules.md#top"),
    ).toBe("local://local_dir/docs/ux-rules.md");
    expect(
      resolveRelativeFileUri("local://local_dir/docs/arch.md", "local_dir", "../README.md"),
    ).toBe("local://local_dir/README.md");
    expect(
      resolveRelativeFileUri("local://local_dir/docs/arch.md", "local_dir", "../../etc/passwd"),
    ).toBeNull();
    expect(
      resolveRelativeFileUri("local://local_dir/docs/arch.md", "local_dir", "https://example.com"),
    ).toBeNull();
  });
});

describe("ProjectFilesView", () => {
  it("loads resources, renders Markdown, toggles source, and navigates relative links", async () => {
    const sdk = wireFilesSdk();
    const onInsert = vi.fn();
    const view = renderWithSdk(
      <ProjectFilesView projectId="proj_acme" onInsertInChat={onInsert} />,
      sdk,
    );

    // Auto-expands the first local resource and shows README.md.
    await waitFor(() =>
      expect(view.container.querySelector('[data-tree-file="local://local_dir/README.md"]')).not.toBeNull(),
    );
    // Remote mount (Google Drive) stays collapsed until clicked.
    expect(callsOf(sdk, "project_files_list").map((c) => c?.mount_id)).toEqual(["local_dir"]);

    // Click README.md to open it in Markdown preview.
    fireEvent.click(need(view.container, '[data-tree-file="local://local_dir/README.md"]'));
    await waitFor(() =>
      expect(need(view.container, '[data-testid="files-markdown-preview"]').textContent).toContain(
        "Acme Product Docs",
      ),
    );

    // Toggle to Source mode shows line-numbered code viewer.
    fireEvent.click(need(view.container, '[data-view-mode="source"]'));
    expect(view.container.querySelector('[data-testid="files-code-viewer"]')).not.toBeNull();

    // Switch back to Preview and click relative doc link to navigate to billing.md.
    fireEvent.click(need(view.container, '[data-view-mode="preview"]'));
    fireEvent.click(need(view.container, '[data-md-link="./specs/billing.md"]'));
    await waitFor(() =>
      expect(need(view.container, '[data-testid="files-markdown-preview"]').textContent).toContain(
        "Half-even rounding.",
      ),
    );

    // Clicking "Chat" emits the file's real insert_path.
    fireEvent.click(need(view.container, '[data-action="insert-in-chat"]'));
    expect(onInsert).toHaveBeenCalledWith(
      "/Users/ant/work/acme-docs/specs/billing.md",
      expect.objectContaining({ uri: "local://local_dir/specs/billing.md" }),
    );
  });

  it("creates and edits a Shared Note inside project_context", async () => {
    const sdk = wireFilesSdk();
    sdk.transport.onInvoke("project_files_write_note", (args) => ({
      project_id: "proj_acme",
      mount_id: "project_context",
      mount_kind: "local_dir",
      mount_label: "Shared Notes",
      uri: `local://project_context/${String(args?.relative_path)}`,
      name: "decisions.md",
      display_path: String(args?.relative_path),
      insert_path: `local://project_context/${String(args?.relative_path)}`,
      writable: true,
      mime_type: "text/markdown",
      content_kind: "markdown",
      content: String(args?.content),
      data_url: null,
      size_bytes: 24,
      total_lines: 2,
      truncated: false,
    }));

    const view = renderWithSdk(<ProjectFilesView projectId="proj_acme" />, sdk);
    await waitFor(() =>
      expect(view.container.querySelector('[data-tree-mount="project_context"]')).not.toBeNull(),
    );

    fireEvent.click(need(view.container, '[data-action="new-note"]'));
    fireEvent.change(need(view.container, '[data-field="new-note-path"]'), {
      target: { value: "decisions" },
    });
    fireEvent.click(need(view.container, '[data-action="create-note"]'));

    await waitFor(() =>
      expect(view.container.querySelector('[data-field="note-editor"]')).not.toBeNull(),
    );
    fireEvent.change(need(view.container, '[data-field="note-editor"]'), {
      target: { value: "# Decisions\nUse SQLite WAL." },
    });
    fireEvent.click(need(view.container, '[data-action="save-note"]'));

    await waitFor(() =>
      expect(need(view.container, '[data-testid="files-markdown-preview"]').textContent).toContain(
        "Use SQLite WAL.",
      ),
    );
    expect(callsOf(sdk, "project_files_write_note").at(-1)).toMatchObject({
      project_id: "proj_acme",
      relative_path: "decisions.md",
      content: "# Decisions\nUse SQLite WAL.",
    });
  });
});

describe("ProjectList Files item & Quick Nav popover", () => {
  it("opens full Files view on row click, and browses + inserts path or opens file from Quick Nav", async () => {
    const sdk = wireFilesSdk();
    const onOpenFiles = vi.fn();
    const onInsertPath = vi.fn();
    const view = renderWithSdk(
      <ProjectList onOpenFiles={onOpenFiles} onInsertFilePath={onInsertPath} />,
      sdk,
    );

    // 1. Clicking the Files row opens the full Files space.
    fireEvent.click(need(view.container, '[data-project-files="proj_acme"]'));
    expect(onOpenFiles).toHaveBeenCalledWith("proj_acme");

    // 2. Clicking the Quick Nav button opens the popover with Recent + Resources.
    fireEvent.click(need(view.container, '[data-quick-files-project="proj_acme"]'));
    await waitFor(() =>
      expect(document.body.querySelector('[data-quick-mount="local_dir"]')).not.toBeNull(),
    );

    // Drill into Product Docs -> specs -> billing.md, then click "Insert path".
    fireEvent.click(need(document.body, '[data-quick-mount="local_dir"]'));
    await waitFor(() =>
      expect(document.body.querySelector('[data-quick-uri="local://local_dir/specs"]')).not.toBeNull(),
    );
    fireEvent.click(need(document.body, '[data-quick-uri="local://local_dir/specs"]'));
    await waitFor(() =>
      expect(
        document.body.querySelector('[data-quick-uri="local://local_dir/specs/billing.md"]'),
      ).not.toBeNull(),
    );

    fireEvent.click(need(document.body, '[data-action="insert-file-path"]'));
    expect(onInsertPath).toHaveBeenCalledWith(
      "/Users/ant/work/acme-docs/specs/billing.md",
      expect.objectContaining({ uri: "local://local_dir/specs/billing.md", name: "billing.md" }),
      "proj_acme",
    );
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();

    // 3. Re-open Quick Nav and click a recent file row to open it in the viewer.
    fireEvent.click(need(view.container, '[data-quick-files-project="proj_acme"]'));
    await waitFor(() =>
      expect(document.body.querySelector('[data-quick-uri="local://local_dir/README.md"]')).not.toBeNull(),
    );
    fireEvent.click(need(document.body, '[data-quick-uri="local://local_dir/README.md"]'));
    expect(onOpenFiles).toHaveBeenLastCalledWith("proj_acme", {
      mount_id: "local_dir",
      uri: "local://local_dir/README.md",
      name: "README.md",
    });
  });
});
