import { useState, type ReactNode } from "react";
import { useLoad } from "../../hooks/useLoad.js";
import type { CatalogLaunchResult } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { CatalogListEntry, ProjectId } from "../../types.js";
import { describeLoadErrors, normalizeCatalogEntries } from "./catalog-entries.js";
import { LaunchForm } from "./LaunchForm.js";
import "./CatalogLauncher.css";

export interface CatalogLauncherProps {
  /**
   * The Project to launch in: the default of a `project` field, and the Project whose Bots a
   * `bot` field offers. Without it a `bot` field offers every Bot.
   */
  projectId?: ProjectId;
  /** The catalog that is open at first. Default: the first catalog. */
  initialCatalogId?: string;
  /** Core started the session of a launched item. */
  onLaunched?: (result: CatalogLaunchResult) => void;
}

/**
 * Lists Workflows and plugin catalogs, and launches an item with a form made from its
 * `launch_schema`.
 */
export function CatalogLauncher(props: CatalogLauncherProps): ReactNode {
  const { projectId } = props;
  const client = useSkinClient();
  const catalogs = useLoad(
    async () => normalizeCatalogEntries(await client.catalog_list()),
    [client],
  );
  const [catalogId, setCatalogId] = useState(props.initialCatalogId);
  const [itemId, setItemId] = useState<string>();

  // While the catalogs load, the panel shows only the loading line.
  const entries = catalogs.loading ? [] : (catalogs.data ?? []);
  const activeEntry =
    catalogId === undefined
      ? entries[0]
      : entries.find((entry) => entry.catalog.catalog_id === catalogId);
  const activeItem = activeEntry?.items.find((item) => item.id === itemId) ?? activeEntry?.items[0];

  function selectCatalog(id: string): void {
    setCatalogId(id);
    setItemId(undefined);
  }

  return (
    <div className="bs-root bs-panel bs-col bs-catalog-launcher">
      <div className="bs-header">
        <h3 className="bs-title">Catalog &amp; Workflow Launcher</h3>
        <button
          type="button"
          className="bs-btn"
          data-action="refresh-catalogs"
          onClick={catalogs.reload}
        >
          Refresh
        </button>
      </div>

      {catalogs.loading && <div className="bs-muted">Loading catalogs...</div>}
      {catalogs.error && <div className="bs-error">{catalogs.error}</div>}
      {!catalogs.loading && catalogs.data?.length === 0 && (
        <div className="bs-muted">No catalogs registered.</div>
      )}

      {entries.map((entry) => (
        <LoadErrors key={entry.catalog.catalog_id} entry={entry} />
      ))}
      {entries.length > 0 && (
        <div className="bs-catalog-tabs">
          {entries.map(({ catalog }) => (
            <button
              key={catalog.catalog_id}
              type="button"
              className="bs-btn"
              data-catalog-id={catalog.catalog_id}
              data-active={catalog === activeEntry?.catalog}
              onClick={() => selectCatalog(catalog.catalog_id)}
            >
              {catalog.title}
            </button>
          ))}
        </div>
      )}

      {activeEntry && (
        <>
          <div className="bs-item-list">
            {activeEntry.items.map((item) => (
              <button
                key={item.id}
                type="button"
                className="bs-item-btn"
                data-item-id={item.id}
                data-active={item === activeItem}
                onClick={() => setItemId(item.id)}
              >
                <div className="bs-title">{item.title}</div>
                {item.description && <div className="bs-muted">{item.description}</div>}
              </button>
            ))}
          </div>
          {/* The key starts the form again with the defaults of the new Project, catalog or item. */}
          <LaunchForm
            key={[projectId, activeEntry.catalog.catalog_id, activeItem?.id].join("\n")}
            entry={activeEntry}
            item={activeItem}
            projectId={projectId}
            onLaunched={props.onLaunched}
          />
        </>
      )}
    </div>
  );
}

/** The sources of a catalog (workflow files, for example) that Core could not load. */
function LoadErrors({ entry }: { entry: CatalogListEntry }): ReactNode {
  const errors = entry.load_errors ?? [];
  if (errors.length === 0) return null;
  return (
    <div className="bs-load-errors" role="alert" data-catalog-errors={entry.catalog.catalog_id}>
      <strong>{describeLoadErrors(entry)}</strong>
      <ul>
        {errors.map((err, index) => (
          <li key={index} data-load-error-file={err.file ?? ""}>
            {err.file && <code>{err.file}</code>}
            <span>{err.file ? `: ${err.reason}` : err.reason}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
