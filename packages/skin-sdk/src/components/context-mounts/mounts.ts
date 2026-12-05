import type { ContextMountSpec } from "../../types.js";

/** The mount kinds that the add form makes. A `plugin` mount comes only from a stored manifest. */
export type MountKind = "local_dir" | "ssh_dir" | "google_drive" | "linear";

export const MOUNT_KINDS: ReadonlyArray<{ kind: MountKind; label: string }> = [
  { kind: "local_dir", label: "Local Directory (local_dir)" },
  { kind: "ssh_dir", label: "SSH Directory (ssh_dir)" },
  { kind: "google_drive", label: "Google Drive (google_drive)" },
  { kind: "linear", label: "Linear (linear)" },
];

/** The text inputs of the add form for each kind, in display order. */
export const MOUNT_FIELDS: Record<MountKind, ReadonlyArray<{ key: string; placeholder: string }>> = {
  local_dir: [
    { key: "path", placeholder: "Directory path (e.g. . or /repo)" },
    { key: "label", placeholder: "Optional label" },
  ],
  ssh_dir: [
    { key: "host", placeholder: "SSH host (e.g. staging.internal)" },
    { key: "path", placeholder: "Remote path (e.g. /srv/app)" },
    { key: "user", placeholder: "SSH user (optional)" },
    { key: "credential", placeholder: "Vault ref ({{BS_SECRET:ssh_key}})" },
  ],
  google_drive: [
    { key: "folder_id", placeholder: "Google Drive Folder ID" },
    { key: "credential", placeholder: "Vault ref ({{BS_SECRET:gdrive_oauth}})" },
  ],
  linear: [
    { key: "team", placeholder: "Linear Team Key (e.g. ACME)" },
    { key: "credential", placeholder: "Vault ref ({{BS_SECRET:linear_token}})" },
    { key: "project", placeholder: "Linear Project (optional)" },
  ],
};

/** The values of the add form. */
export interface MountDraft {
  kind: MountKind;
  /** Text of each input, by the `key` of `MOUNT_FIELDS`. */
  fields: Record<string, string>;
  /** Keep a local context-cache mirror (only for the kinds of `canMirror`). */
  mirror: boolean;
}

export const EMPTY_MOUNT_DRAFT: MountDraft = { kind: "local_dir", fields: {}, mirror: false };

/** True for the kinds that can keep a local mirror of their remote content. */
export function canMirror(kind: MountKind): boolean {
  return kind === "google_drive" || kind === "linear";
}

/** The mount that `draft` describes, or the message that says which values are missing. */
export function mountFromDraft(draft: MountDraft): { mount: ContextMountSpec } | { error: string } {
  const field = (key: string): string => (draft.fields[key] ?? "").trim();
  switch (draft.kind) {
    case "local_dir": {
      const path = field("path");
      if (!path) return { error: "Local directory path is required." };
      return { mount: { kind: "local_dir", path, label: field("label") || null } };
    }
    case "ssh_dir": {
      const host = field("host");
      const path = field("path");
      const credential = field("credential");
      if (!host || !path || !credential) {
        return { error: "SSH host, path, and credential are required." };
      }
      // The form has no port input, so the mount has no port.
      return {
        mount: { kind: "ssh_dir", host, port: null, user: field("user") || null, path, credential },
      };
    }
    case "google_drive": {
      const folder_id = field("folder_id");
      const credential = field("credential");
      if (!folder_id || !credential) {
        return { error: "Google Drive folder_id and credential are required." };
      }
      return {
        mount: { kind: "google_drive", folder_id, credential, cache_mirror: draft.mirror },
      };
    }
    case "linear": {
      const team = field("team");
      const credential = field("credential");
      if (!team || !credential) return { error: "Linear team and credential are required." };
      return {
        mount: {
          kind: "linear",
          team,
          project: field("project") || null,
          credential,
          cache_mirror: draft.mirror,
        },
      };
    }
  }
}

/** Stored mounts first, then local ones that are not already stored. */
export function mergeMounts(
  stored: ContextMountSpec[],
  local: ContextMountSpec[],
): ContextMountSpec[] {
  const seen = new Set(stored.map((m) => JSON.stringify(m)));
  return [...stored, ...local.filter((m) => !seen.has(JSON.stringify(m)))];
}

/** One line of text for a mount in the list. */
export function summarizeMount(m: ContextMountSpec): string {
  switch (m.kind) {
    case "local_dir":
      return `local_dir: ${m.path}${m.label ? ` (${m.label})` : ""}`;
    case "ssh_dir":
      return `ssh_dir: ${m.user ? `${m.user}@` : ""}${m.host}:${m.path}`;
    case "google_drive":
      return `google_drive: ${m.folder_id}${m.cache_mirror ? " [mirrored]" : ""}`;
    case "linear":
      return `linear: ${m.team}${m.project ? ` / ${m.project}` : ""}`;
    case "plugin":
      return `plugin: ${m.connector_id}`;
  }
}
