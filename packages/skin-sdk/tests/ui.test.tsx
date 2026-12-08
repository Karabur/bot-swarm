// Shared UI parts: provider logo fallback and Markdown.
import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ProviderLogo } from "../src/ui/Icon.js";
import { Markdown } from "../src/ui/Markdown.js";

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
});
