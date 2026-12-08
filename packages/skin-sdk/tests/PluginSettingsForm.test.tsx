import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { PluginSettingsForm } from "../src/components/PluginSettingsForm.js";
import type { PluginSettingsPayload, SettingFieldSchema } from "../src/types.js";
import { createTestSdk, hostResult, renderWithSdk, type TestSdk } from "./harness.js";

const SCHEMA: Record<string, SettingFieldSchema> = {
  theme_mode: { type: "select", label: "Theme", options: ["dark", "light"], default: "dark" },
  poll_ms: { type: "integer", label: "Poll MS", default: 500 },
  compact: { type: "boolean", label: "Compact", default: false },
};

function saveCalls(sdk: TestSdk): Array<Record<string, unknown> | undefined> {
  return sdk.transport.calls.filter((c) => c.cmd === "plugin_save_settings").map((c) => c.args);
}

describe("<PluginSettingsForm>", () => {
  it("seeds defaults (or given values), saves changes, and disables Save while saving", async () => {
    const sdk = createTestSdk();
    let finishSave!: () => void;
    sdk.transport.onInvoke(
      "plugin_save_settings",
      () => new Promise<null>((resolve) => { finishSave = () => resolve(null); }),
    );
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm pluginId="skin-classic" schema={SCHEMA} onSaved={onSaved} />,
      sdk,
    );

    const saveBtn = () => container.querySelector<HTMLButtonElement>('[data-action="save-settings"]')!;
    fireEvent.click(container.querySelector('[data-setting-input="compact"]')!);
    fireEvent.click(saveBtn());

    expect(saveBtn().disabled).toBe(true);
    finishSave();

    const values = { theme_mode: "dark", poll_ms: 500, compact: true };
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(values));
    expect(saveCalls(sdk)).toEqual([{ plugin_id: "skin-classic", values }]);
    expect(saveBtn().disabled).toBe(false);
    expect(sdk.transport.calls.some((c) => c.cmd === "plugin_get_settings")).toBe(false);
  });

  it("loads schema and values from Core when no schema prop is provided, and reloads on pluginId change", async () => {
    const sdk = createTestSdk();
    const payload = hostResult<PluginSettingsPayload>("plugin_get_settings");
    sdk.transport.onInvoke("plugin_get_settings", (args) =>
      args?.plugin_id === payload.plugin_id
        ? payload
        : { plugin_id: String(args?.plugin_id), schema: { other_flag: { type: "boolean" } }, values: {} },
    );
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const view = renderWithSdk(
      <PluginSettingsForm pluginId={payload.plugin_id} onSaved={onSaved} />,
      sdk,
    );

    expect(view.container.querySelector<HTMLButtonElement>('[data-action="save-settings"]')?.disabled).toBe(true);
    const [key, value] = Object.entries(payload.values)[0];
    await waitFor(() => {
      expect(view.container.querySelector<HTMLInputElement>(`[data-setting-input="${key}"]`)?.value).toBe(value);
    });

    fireEvent.click(view.container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(payload.values));

    view.rerender(<PluginSettingsForm pluginId="other-plugin" onSaved={onSaved} />);
    await waitFor(() => {
      expect(view.container.querySelector('[data-setting-input="other_flag"]')).toBeTruthy();
    });
  });

  it("validates required settings and parses integer/number fields", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm
        pluginId="plugin-github"
        schema={{
          token_env: { type: "string", label: "Token variable", required: true },
          poll_ms: { type: "integer", default: 500 },
          scale: { type: "number", default: 1 },
          limit: { type: "number", default: 10 },
        }}
        onSaved={onSaved}
      />,
      sdk,
    );

    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    expect(container.textContent).toContain('Required setting "Token variable" cannot be empty.');
    expect(saveCalls(sdk)).toEqual([]);

    fireEvent.change(container.querySelector('[data-setting-input="token_env"]')!, { target: { value: "GH_TOKEN" } });
    fireEvent.change(container.querySelector('[data-setting-input="poll_ms"]')!, { target: { value: "250.9" } });
    fireEvent.change(container.querySelector('[data-setting-input="scale"]')!, { target: { value: "1.5" } });
    fireEvent.change(container.querySelector('[data-setting-input="limit"]')!, { target: { value: "" } });
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);

    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
    expect(onSaved.mock.calls[0][0]).toEqual({
      token_env: "GH_TOKEN",
      poll_ms: 250,
      scale: 1.5,
      limit: undefined,
    });
  });

  it("shows errors from failed load or save", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => {
      throw new Error("unknown plugin");
    });
    const loadView = renderWithSdk(<PluginSettingsForm pluginId="nope" />, sdk);
    await waitFor(() => expect(loadView.container.textContent).toContain("unknown plugin"));
    loadView.unmount();

    sdk.transport.onInvoke("plugin_save_settings", () => {
      throw new Error("approval denied");
    });
    const onSaved = vi.fn();
    const saveView = renderWithSdk(
      <PluginSettingsForm pluginId="skin-classic" schema={SCHEMA} onSaved={onSaved} />,
      sdk,
    );
    fireEvent.click(saveView.container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(saveView.container.textContent).toContain("approval denied"));
    expect(onSaved).not.toHaveBeenCalled();
  });
});
