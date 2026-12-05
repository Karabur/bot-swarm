import { useState, type ReactNode } from "react";
import type { CatalogLaunchResult } from "../../ipc.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import type { CatalogItem, CatalogListEntry, ProjectId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { LaunchField } from "./LaunchField.js";
import {
  activeFields,
  fieldOptions,
  missingRequired,
  resolveValues,
  type LaunchContext,
  type LaunchValues,
} from "./launch-values.js";

export interface LaunchFormProps {
  entry: CatalogListEntry;
  /** The item to launch. Without an item the form shows the catalog's fields and no button. */
  item: CatalogItem | undefined;
  projectId?: ProjectId;
  onLaunched?: (result: CatalogLaunchResult) => void;
}

/**
 * The launch parameters of one catalog item and the Launch button. To start again with the
 * defaults (for another item, for example), give the form a new `key`.
 */
export function LaunchForm({ entry, item, projectId, onLaunched }: LaunchFormProps): ReactNode {
  const client = useSkinClient();
  const world = useWorld();
  // Only the values that the user changed. The defaults of the other fields are read from the
  // World at each render, so they are correct when the World arrives after the catalogs.
  const [edits, setEdits] = useState<LaunchValues>({});
  const [launching, setLaunching] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const ctx: LaunchContext = {
    projectId,
    projects: world.getProjects(),
    bots: world.getBots(projectId),
  };
  const fields = activeFields(entry, item);
  const values = resolveValues(fields, edits, ctx);

  async function launch(target: CatalogItem): Promise<void> {
    const missing = missingRequired(fields, values);
    if (missing) {
      setError(`Required field "${missing.label}" cannot be empty.`);
      return;
    }
    setLaunching(true);
    setError(null);
    setMessage(null);
    try {
      const result = await client.catalog_launch({
        catalog_id: entry.catalog.catalog_id,
        item_id: target.id,
        params: values,
      });
      setMessage(`Launched (${result.status}): ${result.session_id}`);
      onLaunched?.(result);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLaunching(false);
    }
  }

  return (
    <>
      {fields.map((field) => (
        <LaunchField
          key={field.name}
          field={field}
          value={values[field.name]}
          options={fieldOptions(field, ctx)}
          onChange={(value) => setEdits((prev) => ({ ...prev, [field.name]: value }))}
        />
      ))}
      {item && (
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="launch-catalog-item"
          onClick={() => void launch(item)}
        >
          {launching ? "Launching..." : `Launch ${item.title}`}
        </button>
      )}
      {error && <div className="bs-error">{error}</div>}
      {message && <div className="bs-badge">{message}</div>}
    </>
  );
}
