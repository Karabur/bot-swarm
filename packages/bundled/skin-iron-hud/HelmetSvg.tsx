import type { ReactNode, Ref } from "react";

export interface HelmetSvgProps {
  /** The fill of the two eyes and of the arc core. */
  eyeColor: string;
  eyeLeftRef?: Ref<SVGPolygonElement>;
  eyeRightRef?: Ref<SVGPolygonElement>;
}

/** The helmet: a red shell, a gold face plate, two eyes and the arc core on the forehead. */
export function HelmetSvg({ eyeColor, eyeLeftRef, eyeRightRef }: HelmetSvgProps): ReactNode {
  return (
    <svg viewBox="0 0 220 260" className="hud-helmet-svg">
      <path
        d="M110 14 L162 34 L184 92 L176 156 L190 176 L160 226 L132 246 L88 246 L60 226 L30 176 L44 156 L36 92 L58 34 Z"
        fill="#7f1d1d"
        stroke="#eab308"
        strokeWidth="4"
      />
      <path
        d="M72 52 L148 52 L156 122 L142 198 L124 222 L96 222 L78 198 L64 122 Z"
        fill="#eab308"
        opacity="0.9"
      />
      <polygon
        ref={eyeLeftRef}
        id="eye-left"
        points="70,108 102,114 96,126 74,122"
        fill={eyeColor}
      />
      <polygon
        ref={eyeRightRef}
        id="eye-right"
        points="150,108 118,114 124,126 146,122"
        fill={eyeColor}
      />
      <circle id="arc-core" cx="110" cy="74" r="6" fill={eyeColor} />
    </svg>
  );
}
