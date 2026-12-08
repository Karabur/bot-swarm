import { useId, useState, type ReactNode } from "react";
import { useLoad } from "../hooks/useLoad.js";
import { useSkinClient } from "../sdk-context.js";
import type { SettingFieldSchema } from "../types.js";
import { errorMessage } from "../utils/errors.js";

/** The `[settings]` fields of a plugin's `manifest.toml`, by setting key. */
export type SettingsSchema = Record<string, SettingFieldSchema>;
export type SettingValues = Record<string, unknown>;

export interface PluginSettingsFormProps {
  /** The plugin or skin whose settings the form edits. */
  pluginId: string;
  /** The fields of the form. With a schema the form does not load from Core. */
  schema?: SettingsSchema;
  /**
   * The first values of the fields. The form uses them only together with `schema`, and reads
   * them one time for each `pluginId`.
   */
  values?: SettingValues;
  /** Core saved the settings. */
  onSaved?: (values: SettingValues) => void;
}

/** A form for the `[settings]` that a plugin declares in `manifest.toml`. It saves through Core. */
export function PluginSettingsForm(props: PluginSettingsFormProps): ReactNode {
  const { pluginId, schema, onSaved } = props;
  // The key gives each plugin its own load and its own form state.
  if (!schema) return <LoadedSettings key={pluginId} pluginId={pluginId} onSaved={onSaved} />;
  return (
    <SettingsFields
      key={pluginId}
      pluginId={pluginId}
      schema={schema}
      firstValues={props.values ?? {}}
      onSaved={onSaved}
    />
  );
}

/** Loads the schema and the saved values from Core, then shows the fields. */
function LoadedSettings({
  pluginId,
  onSaved,
}: Pick<PluginSettingsFormProps, "pluginId" | "onSaved">): ReactNode {
  const client = useSkinClient();
  const settings = useLoad(
    () => client.plugin_get_settings({ plugin_id: pluginId }),
    [client, pluginId],
  );

  if (settings.data) {
    return (
      <SettingsFields
        pluginId={pluginId}
        schema={settings.data.schema}
        firstValues={settings.data.values}
        onSaved={onSaved}
      />
    );
  }
  return (
    <SettingsPanel pluginId={pluginId} saveLabel="Save Settings">
      {settings.error ? (
        <div className="bs-error">{settings.error}</div>
      ) : (
        <div className="bs-muted">Loading settings...</div>
      )}
    </SettingsPanel>
  );
}

function SettingsFields(props: {
  pluginId: string;
  schema: SettingsSchema;
  firstValues: SettingValues;
  onSaved?: (values: SettingValues) => void;
}): ReactNode {
  const { pluginId, schema } = props;
  const client = useSkinClient();
  const [values, setValues] = useState(() => seedDefaults(schema, props.firstValues));
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const entries = Object.entries(schema);

  async function save(): Promise<void> {
    if (saving) return;
    const missing = missingRequired(schema, values);
    if (missing !== undefined) {
      setError(`Required setting "${missing}" cannot be empty.`);
      return;
    }
    setSaving(true);
    setSaved(false);
    setError(null);
    try {
      await client.plugin_save_settings({ plugin_id: pluginId, values });
      setSaved(true);
      props.onSaved?.(values);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setSaving(false);
    }
  }

  return (
    <SettingsPanel
      pluginId={pluginId}
      saveLabel={saving ? "Saving..." : "Save Settings"}
      onSave={saving ? undefined : () => void save()}
    >
      {entries.length === 0 && <div className="bs-muted">No configurable settings.</div>}
      {entries.map(([key, field]) => (
        <SettingRow
          key={key}
          name={key}
          field={field}
          value={values[key]}
          onChange={(value) => setValues((prev) => ({ ...prev, [key]: value }))}
        />
      ))}
      {error && <div className="bs-error">{error}</div>}
      {saved && <div className="bs-muted">Settings saved.</div>}
    </SettingsPanel>
  );
}

/** The panel and its header. The Save button is disabled while loading or saving. */
function SettingsPanel(props: {
  pluginId: string;
  saveLabel: string;
  onSave?: () => void;
  children: ReactNode;
}): ReactNode {
  return (
    <div className="bs-root bs-panel bs-col bs-plugin-settings-form">
      <div className="bs-header">
        <h3 className="bs-title">{`Settings · ${props.pluginId}`}</h3>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="save-settings"
          disabled={!props.onSave}
          onClick={props.onSave}
        >
          {props.saveLabel}
        </button>
      </div>
      {props.children}
    </div>
  );
}

function SettingRow(props: {
  name: string;
  field: SettingFieldSchema;
  value: unknown;
  onChange: (value: unknown) => void;
}): ReactNode {
  const { name, field } = props;
  const id = useId();
  return (
    <div className="bs-setting-row" data-setting-key={name} data-setting-type={field.type}>
      <label htmlFor={id}>{`${field.label ?? name}${field.required ? " *" : ""}`}</label>
      {field.description && <span className="bs-muted">{field.description}</span>}
      <SettingInput {...props} id={id} />
    </div>
  );
}

function SettingInput({
  id,
  name,
  field,
  value,
  onChange,
}: {
  id: string;
  name: string;
  field: SettingFieldSchema;
  value: unknown;
  onChange: (value: unknown) => void;
}): ReactNode {
  switch (field.type) {
    case "boolean":
      return (
        <input
          id={id}
          type="checkbox"
          data-setting-input={name}
          checked={Boolean(value)}
          onChange={(event) => onChange(event.target.checked)}
        />
      );
    case "select":
      return (
        <select
          id={id}
          className="bs-select"
          data-setting-input={name}
          value={typeof value === "string" ? value : ""}
          onChange={(event) => onChange(event.target.value)}
        >
          {(field.options ?? []).map((option, index) => (
            <option key={index} value={option}>
              {option}
            </option>
          ))}
        </select>
      );
    case "number":
    case "integer": {
      const integer = field.type === "integer";
      // Not controlled: the typed text ("1.", "-") holds more than the number made from it.
      return (
        <input
          id={id}
          className="bs-input"
          type="number"
          step={integer ? "1" : "any"}
          data-setting-input={name}
          defaultValue={value === undefined || value === null ? "" : String(value)}
          onChange={(event) => onChange(parseNumber(event.target.value, integer))}
        />
      );
    }
    default:
      return (
        <input
          id={id}
          className="bs-input"
          type="text"
          data-setting-input={name}
          value={typeof value === "string" ? value : ""}
          onChange={(event) => onChange(event.target.value)}
        />
      );
  }
}

function seedDefaults(schema: SettingsSchema, values: SettingValues): SettingValues {
  const seeded = { ...values };
  for (const [key, field] of Object.entries(schema)) {
    if (seeded[key] === undefined) {
      if (field.default !== undefined) seeded[key] = field.default;
      else if (field.type === "boolean") seeded[key] = false;
    }
    if (field.type === "select" && typeof seeded[key] !== "string") {
      seeded[key] = field.options?.[0] ?? "";
    }
  }
  return seeded;
}

function missingRequired(schema: SettingsSchema, values: SettingValues): string | undefined {
  for (const [key, field] of Object.entries(schema)) {
    const value = values[key];
    if (field.required && (value === undefined || value === null || value === "")) {
      return field.label ?? key;
    }
  }
  return undefined;
}

function parseNumber(text: string, integer: boolean): number | undefined {
  if (text === "") return undefined;
  const parsed = Number(text);
  return integer ? Math.trunc(parsed) : parsed;
}
