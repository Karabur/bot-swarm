// The Settings window: every page takes the shared styles and the sidebar from Core, and the
// sidebar marks a page that needs the user (`bs://settings-attention`).
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";

const DIR = resolve(process.cwd(), "apps/bs-desktop/trusted-assets");
const read = (name: string) => readFileSync(resolve(DIR, name), "utf8");

const PAGES = [
  "providers.html",
  "access.html",
  "settings.html",
  "browser.html",
  "mcp.html",
  "telegram.html",
  "ssh-keys.html",
  "audit.html",
];
const NAV = read("settings-nav.html");
const STYLE_MARKER = "<!-- settings-shell:style -->";
const NAV_MARKER = "<!-- settings-shell:nav -->";

type Listener = (event: { payload?: unknown }) => void;

/** Puts the sidebar into the document as Core serves it for `current`, and runs its script. */
function mountNav(current: string): Listener {
  let listener: Listener = () => {};
  (window as unknown as { __TAURI__: unknown }).__TAURI__ = {
    event: {
      listen: async (name: string, cb: Listener) => {
        expect(name).toBe("bs://settings-attention");
        listener = cb;
        return () => {};
      },
    },
  };
  const link = `href="${current}"`;
  const html = NAV.replace(link, `${link} aria-current="page"`);
  const script = /<script>([\s\S]*)<\/script>/.exec(html)?.[1] ?? "";
  document.body.innerHTML = html.replace(/<script>[\s\S]*<\/script>/, "");
  new Function(script)();
  return (event) => listener(event);
}

const marked = () =>
  Array.from(document.querySelectorAll(".settings-nav a[data-attention]")).map((a) =>
    a.getAttribute("href"),
  );

describe("Settings window pages", () => {
  beforeEach(() => {
    sessionStorage.clear();
    document.body.innerHTML = "";
  });

  it("every page has one place for the shared styles and one for the sidebar", () => {
    for (const page of PAGES) {
      const html = read(page);
      expect(html.split(STYLE_MARKER).length - 1, page).toBe(1);
      expect(html.split(NAV_MARKER).length - 1, page).toBe(1);
      // The shared styles come before the page's own, so a page rule wins.
      expect(html.indexOf(STYLE_MARKER), page).toBeLessThan(html.indexOf("<style>"));
      // The sidebar and the page are the two columns of the body.
      expect(html, page).toMatch(/<body>\s*<!-- settings-shell:nav -->\s*<main class="page( wide)?">/);
      expect(html, page).not.toContain("trust-pill");
    }
  });

  it("renders the Core-owned window indicator in the integrated draggable title bar", () => {
    mountNav("providers.html");
    const titlebar = document.querySelector(".settings-titlebar");
    expect(titlebar).toBeTruthy();
    expect(titlebar?.getAttribute("data-tauri-drag-region")).toBe("deep");
    const pill = titlebar?.querySelector(".trust-pill");
    expect(pill?.textContent?.trim()).toBe("Core-owned window");
    expect(document.querySelector(".settings-nav .trust-pill")).toBeNull();
  });

  it("the sidebar links to every page once", () => {
    mountNav("providers.html");
    const hrefs = Array.from(document.querySelectorAll(".settings-nav a")).map((a) =>
      a.getAttribute("href"),
    );
    expect(hrefs).toEqual(PAGES);
    for (const a of Array.from(document.querySelectorAll(".settings-nav a"))) {
      expect(a.querySelector("svg")).toBeTruthy();
      expect(a.textContent?.trim().length).toBeGreaterThan(0);
    }
    expect(NAV).not.toContain("innerHTML");
    expect(NAV).not.toContain("http://");
    expect(NAV).not.toContain("https://");
  });

  it("marks a page that needs the user, and keeps the mark on the next page", () => {
    const emit = mountNav("providers.html");
    expect(marked()).toEqual([]);

    emit({ payload: { page: "access.html" } });
    emit({ payload: { page: "access.html" } });
    expect(marked()).toEqual(["access.html"]);

    // The user goes to another page: the mark is still there.
    mountNav("ssh-keys.html");
    expect(marked()).toEqual(["access.html"]);

    // The user opens the marked page: the mark goes away and stays away.
    mountNav("access.html");
    expect(marked()).toEqual([]);
    mountNav("providers.html");
    expect(marked()).toEqual([]);
  });

  it("ignores a mark for the open page and a payload that is not a page", () => {
    const emit = mountNav("access.html");
    emit({ payload: { page: "access.html" } });
    emit({ payload: { page: 7 } });
    emit({ payload: null });
    emit({});
    expect(marked()).toEqual([]);
  });

  it("works without the Tauri bridge and with broken stored marks", () => {
    sessionStorage.setItem("bs-settings-attention", "{not json");
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
    const html = NAV.replace('href="audit.html"', 'href="audit.html" aria-current="page"');
    const script = /<script>([\s\S]*)<\/script>/.exec(html)?.[1] ?? "";
    document.body.innerHTML = html.replace(/<script>[\s\S]*<\/script>/, "");
    expect(() => new Function(script)()).not.toThrow();
    expect(marked()).toEqual([]);
  });
});
