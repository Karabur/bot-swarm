import type {
  CatalogItem,
  CatalogListEntry,
  LaunchParamField,
  ProjectId,
  WorldBot,
  WorldProject,
} from "../../types.js";

/** What the defaults and the choices of a launch form come from. */
export interface LaunchContext {
  /** The Project that the launcher is open for. */
  projectId?: ProjectId;
  projects: WorldProject[];
  /** The Bots that a `bot` field offers. */
  bots: WorldBot[];
}

export interface FieldOption {
  value: string;
  label: string;
}

export type LaunchValues = Record<string, unknown>;

/**
 * The fields of a launch form: the catalog's `launch_schema`, then the item's `inputs`. An
 * item field replaces the catalog field that has the same name.
 */
export function activeFields(
  entry: CatalogListEntry,
  item: CatalogItem | undefined,
): LaunchParamField[] {
  const byName = new Map<string, LaunchParamField>();
  for (const field of entry.catalog.launch_schema) byName.set(field.name, field);
  for (const field of item?.inputs ?? []) byName.set(field.name, field);
  return Array.from(byName.values());
}

/** The choices of a `project`, `bot` or `select` field. `null` for the other kinds. */
export function fieldOptions(field: LaunchParamField, ctx: LaunchContext): FieldOption[] | null {
  switch (field.kind) {
    case "project":
      return ctx.projects.map((project) => ({ value: project.id, label: project.name }));
    case "bot":
      return ctx.bots.map((bot) => ({ value: bot.id, label: bot.name }));
    case "select":
      return field.options.map((option) => ({ value: option, label: option }));
    default:
      return null;
  }
}

/** The value of a field that has no `default` and that the user did not change. */
function emptyValue(field: LaunchParamField, ctx: LaunchContext): unknown {
  switch (field.kind) {
    case "project":
      return ctx.projectId;
    case "boolean":
      return false;
    case "file_list":
    case "context_items":
      return [];
    default:
      return "";
  }
}

/**
 * The value of each field: what the user entered (`edits`), else the field's default. A field
 * with choices always gets one of them (the first one, when the value is not a choice), so the
 * value that is sent is the one that the select shows.
 */
export function resolveValues(
  fields: LaunchParamField[],
  edits: LaunchValues,
  ctx: LaunchContext,
): LaunchValues {
  const values: LaunchValues = {};
  for (const field of fields) {
    let value = Object.hasOwn(edits, field.name)
      ? edits[field.name]
      : (field.default ?? emptyValue(field, ctx));
    const options = fieldOptions(field, ctx);
    if (options && !options.some((option) => option.value === value)) {
      value = options[0]?.value ?? "";
    }
    values[field.name] = value;
  }
  return values;
}

/** The first required field that has no value, if there is one. */
export function missingRequired(
  fields: LaunchParamField[],
  values: LaunchValues,
): LaunchParamField | undefined {
  return fields.find((field) => {
    const value = values[field.name];
    const empty =
      value === undefined ||
      value === null ||
      value === "" ||
      (Array.isArray(value) && value.length === 0);
    return field.required && empty;
  });
}

/** `"a, b"` for `["a", "b"]`: the text of a `file_list` or `context_items` input. */
export function listText(value: unknown): string {
  if (Array.isArray(value)) return value.map(String).join(", ");
  return typeof value === "string" ? value : "";
}

/** The entries of a comma-separated text, without spaces around them and without empty ones. */
export function parseList(text: string): string[] {
  return text
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
}
