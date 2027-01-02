// Shared UI parts: provider logo fallback and Markdown.
import { fireEvent, render, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ProviderLogo } from "../src/ui/Icon.js";
import { Markdown } from "../src/ui/Markdown.js";
import { callsOf, createTestSdk, renderWithSdk } from "./harness.js";

describe("<ProviderLogo>", () => {
  it("falls back to an outline plug icon and maps api:* endpoints to the api family", () => {
    const api = render(<ProviderLogo providerId="api:openrouter" />).container.querySelector("svg")!;
    expect(api.getAttribute("data-provider")).toBe("api");
    expect(api.getAttribute("fill")).toBe("none");

    const claude = render(<ProviderLogo providerId="claude" />).container.querySelector("svg")!;
    expect(claude.getAttribute("data-provider")).toBe("claude");
    expect(claude.getAttribute("fill")).toBe("currentColor");

    const grok = render(<ProviderLogo providerId="grok" />).container.querySelector("svg")!;
    expect(grok.getAttribute("data-provider")).toBe("grok");
    expect(grok.getAttribute("fill")).toBe("currentColor");
  });
});

describe("<Markdown>", () => {
  it("renders headings, numbered lists and tables as text-only DOM", () => {
    const text = [
      "# Title <img src=x onerror=alert(1)>",
      "### Sub",
      "3. three",
      "4) four",
      "- bullet",
      "",
      "| a | b |",
      "|:--|:-:|",
      "| [x](javascript:alert(1)) | `c\\|d` |",
      "| only one |",
    ].join("\n");
    const host = render(<Markdown text={text} />).container;

    expect(host.querySelector("h1")?.textContent).toBe("Title <img src=x onerror=alert(1)>");
    expect(host.querySelector("img")).toBeNull();
    expect(host.querySelector("h3")?.textContent).toBe("Sub");
    const ol = host.querySelector("ol");
    expect(ol?.getAttribute("start")).toBe("3");
    expect(ol?.querySelectorAll("li").length).toBe(2);
    expect(host.querySelector("ul li")?.textContent).toBe("bullet");
    const rows = host.querySelectorAll("table tbody tr");
    expect(rows.length).toBe(2);
    expect(host.querySelector("a")).toBeNull();
    expect(rows[0].querySelectorAll("td")[0].textContent).toBe("[x](javascript:alert(1))");
    expect(rows[0].querySelector("td code")?.textContent).toBe("c|d");
    expect(rows[1].querySelectorAll("td").length).toBe(2);
    expect(host.querySelector("th")?.style.textAlign).toBe("left");
    expect(host.querySelectorAll("th")[1].style.textAlign).toBe("center");
  });

  it("renders code blocks, inline marks and http links, and never raw HTML", () => {
    const text = [
      "Here is a **fix** in *one* `line`:",
      "```ts",
      "const x = 1;",
      "```",
      "<script>window.__xss=1</script> [bad](javascript:alert(1)) [ok](https://example.com/a)",
    ].join("\n");
    const host = render(<Markdown text={text} />).container;

    expect(host.querySelector("strong")?.textContent).toBe("fix");
    expect(host.querySelector("em")?.textContent).toBe("one");
    expect(host.querySelector("p code")?.textContent).toBe("line");
    const pre = host.querySelector("pre");
    expect(pre?.getAttribute("data-lang")).toBe("ts");
    expect(pre?.textContent).toBe("const x = 1;");
    expect(host.querySelector("script")).toBeNull();
    expect(host.textContent).toContain("<script>window.__xss=1</script>");
    const links = host.querySelectorAll("a");
    expect(links.length).toBe(1);
    expect(links[0].getAttribute("href")).toBe("https://example.com/a");
    expect(links[0].getAttribute("rel")).toBe("noopener noreferrer");
  });

  it("auto-links bare and angle-bracket URLs, trims trailing punctuation, and opens links via Core", () => {
    const sdk = createTestSdk();
    const text = [
      "Visit https://example.com/docs_(v2). Also <https://example.org/guide> and [mail](mailto:hi@example.com).",
      "Inline code `https://ignored.example` stays code.",
    ].join("\n");
    const host = renderWithSdk(<Markdown text={text} />, sdk).container;

    const links = Array.from(host.querySelectorAll("a"));
    expect(links.map((a) => a.getAttribute("href"))).toEqual([
      "https://example.com/docs_(v2)",
      "https://example.org/guide",
      "mailto:hi@example.com",
    ]);
    expect(host.querySelector("code")?.textContent).toBe("https://ignored.example");

    fireEvent.click(links[0]!);
    fireEvent.click(links[2]!);
    expect(callsOf(sdk, "open_external_url")).toEqual([
      { url: "https://example.com/docs_(v2)" },
      { url: "mailto:hi@example.com" },
    ]);
  });

  it("displays remote, data, local, and linked Markdown images with zoom lightbox and safe fallbacks", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_image_get", () => ({
      mime: "image/png",
      data_url: "data:image/png;base64,iVBORw0KGgo=",
      size: 8,
    }));
    const onExternal = vi.fn();
    const text = [
      '![Remote chart](https://example.com/chart.png "Quarterly revenue")',
      "![Local shot](/tmp/shot.png)",
      "![Inline png](data:image/png;base64,iVBORw0KGgo=)",
      "![Bad svg](data:image/svg+xml;base64,PHN2Zy8+)",
      "![Bad scheme](javascript:alert(1))",
      "[![Badge](https://example.com/badge.png)](https://example.com/build)",
    ].join("\n\n");

    const host = renderWithSdk(
      <Markdown
        text={text}
        projectId="proj_acme"
        sessionId="sess_1"
        onOpenExternalLink={onExternal}
      />,
      sdk,
    ).container;

    // Local image resolves through chat_image_get with project/session context.
    await waitFor(() =>
      expect(callsOf(sdk, "chat_image_get")).toEqual([
        { path: "/tmp/shot.png", project_id: "proj_acme", session_id: "sess_1" },
      ]),
    );
    await waitFor(() => {
      const imgs = Array.from(host.querySelectorAll("img"));
      expect(imgs.map((img) => img.getAttribute("src"))).toEqual([
        "https://example.com/chart.png",
        "data:image/png;base64,iVBORw0KGgo=",
        "data:image/png;base64,iVBORw0KGgo=",
        "https://example.com/badge.png",
      ]);
    });

    // Unsafe data:image/svg+xml and javascript: stay plain text.
    expect(host.textContent).toContain("![Bad svg](data:image/svg+xml;base64,PHN2Zy8+)");
    expect(host.textContent).toContain("![Bad scheme](javascript:alert(1))");

    // Clicking a standalone image opens the full-size overlay; Escape closes it.
    const remoteBtn = host.querySelector('[data-testid="md-image"]')!;
    fireEvent.click(remoteBtn);
    expect(document.body.querySelector('[data-testid="image-overlay"] img')?.getAttribute("src")).toBe(
      "https://example.com/chart.png",
    );
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();

    // Clicking a linked image opens its target link instead of the zoom overlay.
    const badgeLink = host.querySelector('a[href="https://example.com/build"]')!;
    fireEvent.click(badgeLink);
    expect(onExternal).toHaveBeenCalledWith("https://example.com/build");
    expect(document.body.querySelector('[data-testid="image-overlay"]')).toBeNull();

    // A broken remote image falls back to a clickable external link.
    const remoteImg = host.querySelector('img[src="https://example.com/chart.png"]')!;
    fireEvent.error(remoteImg);
    const fallbackLink = host.querySelector('[data-testid="md-image-fallback"] a')!;
    expect(fallbackLink.getAttribute("href")).toBe("https://example.com/chart.png");
    fireEvent.click(fallbackLink);
    expect(onExternal).toHaveBeenCalledWith("https://example.com/chart.png");
  });

  it("makes project file paths clickable only when they resolve to real project files", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("project_files_resolve", (args) => {
      const paths = (args?.paths as string[]) ?? [];
      return paths.flatMap((query): Array<{
        query: string;
        mount_id: string;
        uri: string;
        name: string;
        display_path: string;
        insert_path: string;
        line: number | null;
      }> => {
        if (query === "docs/concept/demo1_plain_forest_key_v2.png") {
          return [
            {
              query,
              mount_id: "local_dir",
              uri: "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png",
              name: "demo1_plain_forest_key_v2.png",
              display_path: "docs/concept/demo1_plain_forest_key_v2.png",
              insert_path: "/repo/docs/concept/demo1_plain_forest_key_v2.png",
              line: null,
            },
          ];
        }
        if (query === "docs/concept/demo2_cliff_fortress_key_v2.png") {
          return [
            {
              query,
              mount_id: "local_dir",
              uri: "local://local_dir/docs/concept/demo2_cliff_fortress_key_v2.png",
              name: "demo2_cliff_fortress_key_v2.png",
              display_path: "docs/concept/demo2_cliff_fortress_key_v2.png",
              insert_path: "/repo/docs/concept/demo2_cliff_fortress_key_v2.png",
              line: null,
            },
          ];
        }
        if (query === "src/main.rs:42") {
          return [
            {
              query,
              mount_id: "local_dir",
              uri: "local://local_dir/src/main.rs",
              name: "main.rs",
              display_path: "src/main.rs",
              insert_path: "/repo/src/main.rs",
              line: 42,
            },
          ];
        }
        return [];
      });
    });

    const onOpenFile = vi.fn();
    const text = [
      "1. **Равнина и лес:** `docs/concept/demo1_plain_forest_key_v2.png`",
      "2. **Обрыв:** `docs/concept/demo2_cliff_fortress_key_v2.png`",
      "Missing `docs/missing.png` stays code, and bare src/main.rs:42 opens at line 42.",
    ].join("\n");

    const host = renderWithSdk(
      <Markdown text={text} projectId="proj_acme" onOpenFile={onOpenFile} />,
      sdk,
    ).container;

    await waitFor(() =>
      expect(host.querySelectorAll("button[data-file-path]").length).toBe(3),
    );

    const png1 = host.querySelector(
      'button[data-file-path="docs/concept/demo1_plain_forest_key_v2.png"]',
    )!;
    const png2 = host.querySelector(
      'button[data-file-path="docs/concept/demo2_cliff_fortress_key_v2.png"]',
    )!;
    const mainRs = host.querySelector('button[data-file-path="src/main.rs"]')!;

    fireEvent.click(png1);
    fireEvent.click(png2);
    fireEvent.click(mainRs);

    expect(onOpenFile).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({
        uri: "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png",
        line: null,
      }),
    );
    expect(onOpenFile).toHaveBeenNthCalledWith(
      2,
      expect.objectContaining({
        uri: "local://local_dir/docs/concept/demo2_cliff_fortress_key_v2.png",
        line: null,
      }),
    );
    expect(onOpenFile).toHaveBeenNthCalledWith(
      3,
      expect.objectContaining({
        uri: "local://local_dir/src/main.rs",
        line: 42,
      }),
    );

    // Non-matching inline code remains a regular <code> element, never a button.
    expect(host.querySelector('button[data-file-path="docs/missing.png"]')).toBeNull();
    expect(Array.from(host.querySelectorAll("code")).map((el) => el.textContent)).toContain(
      "docs/missing.png",
    );
  });

  it("makes real project file paths inside fenced code blocks clickable while leaving globs plain", async () => {
    const sdk = createTestSdk();
    const realFiles = new Set([
      "/Users/ant/work/super-game/docs/concept/demo1_plain_start_godot_v1.jpg",
      "/Users/ant/work/super-game/docs/concept/demo1_plain_road_godot_v1.jpg",
    ]);
    sdk.transport.onInvoke("project_files_resolve", (args) => {
      const paths = (args?.paths as string[]) ?? [];
      return paths.flatMap((query) =>
        realFiles.has(query)
          ? [
              {
                query,
                mount_id: "local_dir",
                uri: `local://local_dir/${query.replace("/Users/ant/work/super-game/", "")}`,
                name: query.split("/").at(-1) ?? query,
                display_path: query.replace("/Users/ant/work/super-game/", ""),
                insert_path: query,
                line: null,
              },
            ]
          : [],
      );
    });

    const onOpenFile = vi.fn();
    const text = [
      "```",
      "/Users/ant/work/super-game/docs/concept/demo1_plain_start_godot_v1.jpg",
      "/Users/ant/work/super-game/docs/concept/demo1_plain_road_godot_v1.jpg",
      "```",
      "",
      "```",
      "open /Users/ant/work/super-game/docs/concept/demo*_godot_v1.jpg",
      "```",
    ].join("\n");

    const host = renderWithSdk(
      <Markdown text={text} projectId="proj_acme" onOpenFile={onOpenFile} />,
      sdk,
    ).container;

    await waitFor(() =>
      expect(host.querySelectorAll("pre button[data-file-path]").length).toBe(2),
    );
    const buttons = Array.from(host.querySelectorAll("pre button[data-file-path]"));
    expect(buttons.map((b) => b.getAttribute("data-file-path"))).toEqual([
      "docs/concept/demo1_plain_start_godot_v1.jpg",
      "docs/concept/demo1_plain_road_godot_v1.jpg",
    ]);

    fireEvent.click(buttons[0]!);
    expect(onOpenFile).toHaveBeenCalledWith(
      expect.objectContaining({
        uri: "local://local_dir/docs/concept/demo1_plain_start_godot_v1.jpg",
      }),
    );

    // The glob command stays plain text inside its code block.
    const pres = host.querySelectorAll("pre");
    expect(pres[1]?.querySelectorAll("button").length).toBe(0);
    expect(pres[1]?.textContent).toBe(
      "open /Users/ant/work/super-game/docs/concept/demo*_godot_v1.jpg",
    );
  });
});
