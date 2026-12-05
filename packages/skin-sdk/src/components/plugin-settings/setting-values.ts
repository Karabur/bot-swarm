import type { SettingFieldSchema } from "../../types.js";

/** The `[settings]` fields of a plugin's `manifest.toml`, by setting key. */
export type SettingsSchema = Record<string, SettingFieldSchema>;
export type SettingValues = Record<string, unknown>;

/** `values`, with the default of each field of `schema` that has no value yet. */
export function seedDefaults(schema: SettingsSchema, values: SettingValues): SettingValues {
  const seeded = { ...values };
  for (const [key, field] of Object.entries(schema)) {
    if (seeded[key] === undefined) {
      if (field.default !== undefined) seeded[key] = field.default;
      else if (field.type === "boolean") seeded[key] = false;
    }
    // A select always shows one of its options, so its value must be one too.
    if (field.type === "select" && typeof seeded[key] !== "string") {
      seeded[key] = field.options?.[0] ?? "";
    }
  }
  return seeded;
}

/** The label of the first required field that has no value, if there is one. */
export function missingRequired(schema: SettingsSchema, values: SettingValues): string | undefined {
  for (const [key, field] of Object.entries(schema)) {
    const value = values[key];
    if (field.required && (value === undefined || value === null || value === "")) {
      return field.label ?? key;
    }
  }
  return undefined;
}

/** The value of a number input: `undefined` when it is empty, a whole number for `integer`. */
export function parseNumber(text: string, integer: boolean): number | undefined {
  if (text === "") return undefined;
  const parsed = Number(text);
  return integer ? Math.trunc(parsed) : parsed;
}
