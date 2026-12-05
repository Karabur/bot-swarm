import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { PluginSettingsForm } from "../src/components/plugin-settings/PluginSettingsForm.js";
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
  it("shows the fields of a given schema and saves the values", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container, getByRole } = renderWithSdk(
      <PluginSettingsForm pluginId="skin-classic" schema={SCHEMA} onSaved={onSaved} />,
      sdk,
    );

    expect(getByRole("heading").textContent).toBe("Settings · skin-classic");
    for (const [key, type] of [
      ["theme_mode", "select"],
      ["poll_ms", "integer"],
      ["compact", "boolean"],
    ]) {
      const row = container.querySelector(`[data-setting-key="${key}"]`);
      expect(row?.getAttribute("data-setting-type")).toBe(type);
    }
    expect(
      container.querySelector<HTMLSelectElement>('[data-setting-input="theme_mode"]')?.value,
    ).toBe("dark");

    fireEvent.click(container.querySelector('[data-setting-input="compact"]')!);
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);

    const values = { theme_mode: "dark", poll_ms: 500, compact: true };
    await waitFor(() => {
      expect(saveCalls(sdk)).toEqual([{ plugin_id: "skin-classic", values }]);
    });
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(values));
    expect(container.textContent).toContain("Settings saved.");
    // A given schema needs no load.
    expect(sdk.transport.calls.some((c) => c.cmd === "plugin_get_settings")).toBe(false);
  });

  it("uses the given values before the defaults of the schema", () => {
    const sdk = createTestSdk();
    const { container } = renderWithSdk(
      <PluginSettingsForm
        pluginId="skin-classic"
        schema={SCHEMA}
        values={{ theme_mode: "light", poll_ms: 250, compact: true }}
      />,
      sdk,
    );
    const input = (key: string) =>
      container.querySelector<HTMLInputElement>(`[data-setting-input="${key}"]`)!;
    expect(input("theme_mode").value).toBe("light");
    expect(input("poll_ms").value).toBe("250");
    expect(input("compact").checked).toBe(true);
  });

  it("loads the schema and the values from Core when it gets no schema", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", (args) => ({
      plugin_id: args?.plugin_id,
      schema: {
        eye_idle_color: { type: "string", label: "Eye colour", description: "A CSS colour" },
      },
      values: { eye_idle_color: "#22d3ee" },
    }));
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm pluginId="skin-iron-hud" onSaved={onSaved} />,
      sdk,
    );

    expect(container.textContent).toContain("Loading settings...");
    // There is nothing to save before the settings arrive.
    expect(
      container.querySelector<HTMLButtonElement>('[data-action="save-settings"]')?.disabled,
    ).toBe(true);

    const input = await waitFor(() => {
      const found = container.querySelector<HTMLInputElement>(
        '[data-setting-input="eye_idle_color"]',
      );
      expect(found).toBeTruthy();
      return found!;
    });
    expect(input.value).toBe("#22d3ee");
    expect(container.querySelector('[data-setting-key="eye_idle_color"]')?.textContent).toContain(
      "A CSS colour",
    );
    expect(sdk.transport.calls.find((c) => c.cmd === "plugin_get_settings")?.args).toEqual({
      plugin_id: "skin-iron-hud",
    });

    fireEvent.change(input, { target: { value: "#22c55e" } });
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith({ eye_idle_color: "#22c55e" }));
    expect(saveCalls(sdk)).toEqual([
      { plugin_id: "skin-iron-hud", values: { eye_idle_color: "#22c55e" } },
    ]);
  });

  it("shows the settings of the real host (`contract/responses.json`)", async () => {
    const sdk = createTestSdk();
    const payload = hostResult<PluginSettingsPayload>("plugin_get_settings");
    sdk.transport.onInvoke("plugin_get_settings", () => payload);
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm pluginId={payload.plugin_id} onSaved={onSaved} />,
      sdk,
    );

    const [key, value] = Object.entries(payload.values)[0];
    await waitFor(() => {
      expect(
        container.querySelector<HTMLInputElement>(`[data-setting-input="${key}"]`)?.value,
      ).toBe(value);
    });
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(payload.values));
  });

  it("shows the error of a failed load", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => {
      throw new Error("unknown plugin");
    });
    const { container } = renderWithSdk(<PluginSettingsForm pluginId="nope" />, sdk);
    await waitFor(() => expect(container.textContent).toContain("unknown plugin"));
    expect(container.textContent).not.toContain("Loading settings...");
  });

  it("says so when the plugin has no settings", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "plain",
      schema: {},
      values: {},
    }));
    const { container } = renderWithSdk(<PluginSettingsForm pluginId="plain" />, sdk);
    await waitFor(() => expect(container.textContent).toContain("No configurable settings."));
  });

  it("does not save while a required setting is empty", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm
        pluginId="plugin-github"
        schema={{ token_env: { type: "string", label: "Token variable", required: true } }}
        onSaved={onSaved}
      />,
      sdk,
    );
    expect(container.querySelector('[data-setting-key="token_env"] label')?.textContent).toBe(
      "Token variable *",
    );

    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    const required = 'Required setting "Token variable" cannot be empty.';
    expect(container.textContent).toContain(required);
    expect(saveCalls(sdk)).toEqual([]);

    fireEvent.change(container.querySelector('[data-setting-input="token_env"]')!, {
      target: { value: "GH_TOKEN" },
    });
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith({ token_env: "GH_TOKEN" }));
    expect(container.textContent).not.toContain(required);
  });

  it("saves numbers as numbers, whole ones for an integer, and nothing for an empty input", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm
        pluginId="skin-classic"
        schema={{
          poll_ms: { type: "integer", default: 500 },
          scale: { type: "number", default: 1 },
          limit: { type: "number", default: 10 },
        }}
        onSaved={onSaved}
      />,
      sdk,
    );
    const input = (key: string) =>
      container.querySelector<HTMLInputElement>(`[data-setting-input="${key}"]`)!;
    expect(input("poll_ms").step).toBe("1");
    expect(input("scale").step).toBe("any");

    fireEvent.change(input("poll_ms"), { target: { value: "250.9" } });
    fireEvent.change(input("scale"), { target: { value: "1.5" } });
    fireEvent.change(input("limit"), { target: { value: "" } });
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);

    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
    expect(onSaved.mock.calls[0][0]).toEqual({ poll_ms: 250, scale: 1.5, limit: undefined });
  });

  it("shows the error of a failed save and does not report it as saved", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_save_settings", () => {
      throw new Error("approval denied");
    });
    const onSaved = vi.fn();
    const { container } = renderWithSdk(
      <PluginSettingsForm pluginId="skin-classic" schema={SCHEMA} onSaved={onSaved} />,
      sdk,
    );
    fireEvent.click(container.querySelector('[data-action="save-settings"]')!);
    await waitFor(() => expect(container.textContent).toContain("approval denied"));
    expect(onSaved).not.toHaveBeenCalled();
    expect(container.textContent).not.toContain("Settings saved.");
  });

  it("loads again and starts a new form when the plugin changes", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", (args) => ({
      plugin_id: args?.plugin_id,
      schema: { [`${String(args?.plugin_id)}_name`]: { type: "string" } },
      values: {},
    }));
    const view = renderWithSdk(<PluginSettingsForm pluginId="one" />, sdk);
    await waitFor(() => {
      expect(view.container.querySelector('[data-setting-input="one_name"]')).toBeTruthy();
    });

    view.rerender(<PluginSettingsForm pluginId="two" />);
    expect(view.container.querySelector('[data-setting-input="one_name"]')).toBeNull();
    await waitFor(() => {
      expect(view.container.querySelector('[data-setting-input="two_name"]')).toBeTruthy();
    });
  });
});
