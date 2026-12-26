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
});
