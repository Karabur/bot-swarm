import { useEffect, type HTMLAttributeReferrerPolicy, type ReactNode } from "react";
import { createPortal } from "react-dom";

export interface ImageOverlayProps {
  src: string;
  alt: string;
  caption?: string;
  referrerPolicy?: HTMLAttributeReferrerPolicy;
  onClose: () => void;
}

/** Full-size image lightbox shared by composer drafts, message attachments, and Markdown images. */
export function ImageOverlay({
  src,
  alt,
  caption,
  referrerPolicy,
  onClose,
}: ImageOverlayProps): ReactNode {
  useEffect(() => {
    const onKey = (ev: KeyboardEvent): void => {
      if (ev.key === "Escape") {
        ev.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  if (typeof document === "undefined") return null;

  return createPortal(
    <div
      className="bs-image-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={caption || alt || "Image preview"}
      data-testid="image-overlay"
      onClick={onClose}
    >
      <img src={src} alt={alt} referrerPolicy={referrerPolicy} />
      {caption && <span className="bs-image-overlay-caption">{caption}</span>}
    </div>,
    document.body,
  );
}
