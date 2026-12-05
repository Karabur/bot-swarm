import { createElement, type ReactNode } from "react";
import { ICONS, PROVIDER_LOGOS, type IconName, type IconNode } from "../utils/icons.js";

type SvgAttrs = Record<string, string | number | undefined>;

/** `clip-rule` becomes `clipRule`, the name React uses for the attribute. */
function camelCaseAttrs(attrs: SvgAttrs): SvgAttrs {
  const out: SvgAttrs = {};
  for (const [name, value] of Object.entries(attrs)) {
    out[name.replace(/-([a-z])/g, (_, letter: string) => letter.toUpperCase())] = value;
  }
  return out;
}

function Svg(props: { node: IconNode; className?: string; attrs: SvgAttrs }): ReactNode {
  return (
    <svg
      viewBox="0 0 24 24"
      width="1em"
      height="1em"
      aria-hidden="true"
      focusable="false"
      className={props.className}
      {...props.attrs}
    >
      {props.node.map(([tag, attrs], index) =>
        createElement(tag, { key: index, ...camelCaseAttrs(attrs) }),
      )}
    </svg>
  );
}

const OUTLINE: SvgAttrs = {
  fill: "none",
  stroke: "currentColor",
  strokeWidth: 2,
  strokeLinecap: "round",
  strokeLinejoin: "round",
};

/**
 * A Lucide outline icon as an inline `<svg>`. It is 1em square and uses `currentColor`, so it
 * takes the size and color of the text around it. Set `width` and `height` in CSS to change
 * the size. To use a new icon, add it to `ICONS` first.
 */
export function Icon({ name, className = "bs-icon" }: { name: IconName; className?: string }): ReactNode {
  return <Svg node={ICONS[name]} className={className} attrs={OUTLINE} />;
}

/** `claude` for `claude`, and `api` for an `api:<name>` endpoint. */
function providerFamily(providerId: string): string {
  return providerId.startsWith("api:") ? "api" : providerId;
}

/**
 * The provider's logo, filled with `currentColor`. A provider with no logo (an `api:*`
 * endpoint, for example) gets the Lucide `plug` icon. `data-provider` holds the provider
 * family for styling.
 */
export function ProviderLogo({ providerId, className }: { providerId: string; className?: string }): ReactNode {
  const logo = PROVIDER_LOGOS[providerId];
  const family = { "data-provider": providerFamily(providerId) };
  if (!logo) {
    return <Svg node={ICONS.plug} className={className} attrs={{ ...OUTLINE, ...family }} />;
  }
  return (
    <Svg
      node={logo.node}
      className={className}
      attrs={{ fill: "currentColor", fillRule: "evenodd", ...family }}
    />
  );
}
