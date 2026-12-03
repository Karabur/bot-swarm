/** Safe DOM creation helper: never writes untrusted HTML via `innerHTML`. */
export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: {
    className?: string;
    text?: string;
    attrs?: Record<string, string>;
    onClick?: (ev: MouseEvent) => void;
    dataset?: Record<string, string>;
  },
  children?: Array<Node | string | null | undefined>,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (attrs?.className) {
    node.className = attrs.className;
  }
  if (attrs?.text !== undefined) {
    node.textContent = attrs.text;
  }
  if (attrs?.attrs) {
    for (const [k, v] of Object.entries(attrs.attrs)) {
      node.setAttribute(k, v);
    }
  }
  if (attrs?.dataset) {
    for (const [k, v] of Object.entries(attrs.dataset)) {
      node.dataset[k] = v;
    }
  }
  if (attrs?.onClick) {
    const handler = attrs.onClick;
    node.addEventListener("click", (ev) => handler(ev as MouseEvent));
  }
  if (children) {
    for (const child of children) {
      if (child === null || child === undefined) continue;
      if (typeof child === "string") {
        node.appendChild(document.createTextNode(child));
      } else {
        node.appendChild(child);
      }
    }
  }
  return node;
}

export function clearElement(target: Element): void {
  while (target.firstChild) {
    target.removeChild(target.firstChild);
  }
}

export function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string | number>,
  children?: SVGElement[],
): SVGElementTagNameMap[K] {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, String(v));
    }
  }
  if (children) {
    for (const child of children) {
      node.appendChild(child);
    }
  }
  return node;
}

/**
 * The focused element, looking into open shadow roots. It walks down from the document, so
 * each shadow root it asks holds the focused element.
 */
export function deepActiveElement(): Element | null {
  let active: Element | null = document.activeElement;
  while (active?.shadowRoot?.activeElement) {
    active = active.shadowRoot.activeElement;
  }
  return active;
}
