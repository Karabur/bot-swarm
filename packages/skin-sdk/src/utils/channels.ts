/**
 * Group chat channel ids (review-3 U24). Desktop and mobile share one conversation per Project:
 * `proj:<project_id>:workspace`. The short names older clients used (`workspace`, `group`) mean
 * that channel; Core maps them the same way.
 */

/** Topic of a Project's own group chat channel. */
export const PROJECT_WORKSPACE_TOPIC = "workspace";

/** The name that the user sees for a Project's group chat. */
export const EVERYONE_LABEL = "Everyone";

const LEGACY_ALIASES = ["workspace", "group"];

/** `proj:<project_id>:workspace`. */
export function projectWorkspaceChannelId(projectId: string): string {
  return `proj:${projectId}:${PROJECT_WORKSPACE_TOPIC}`;
}

/** A legacy short name (or empty id) with a Project becomes the Project's canonical channel. */
export function canonicalChannelId(channelId: string, projectId?: string | null): string {
  const bare = channelId.trim().replace(/^#/, "");
  if (projectId && (bare === "" || LEGACY_ALIASES.includes(bare.toLowerCase()))) {
    return projectWorkspaceChannelId(projectId);
  }
  return channelId;
}

/** The name shown after `#`: the topic of `proj:<id>:<topic>` / `global:<topic>`. */
export function channelDisplayName(channelId: string): string {
  const m = /^(?:proj:[^:]+|global):(.+)$/.exec(channelId);
  return m ? m[1] : channelId;
}
