import type { ChatAttachmentUpload } from "../../ipc.js";
import type { ChatAttachment } from "../../types.js";

/** Most images in one message (the host checks it again). */
export const MAX_IMAGES_PER_MESSAGE = 8;
/** Largest image, in bytes (10 MiB; the host checks it again). */
export const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
/** The image types a message can carry. */
export const IMAGE_TYPES: readonly string[] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/** An image pasted into the composer, not sent yet. */
export interface DraftImage {
  key: string;
  /** `image 3`: the draft text refers to it as `[image 3]`. */
  label: string;
  file: File;
  /** An object URL for the thumbnail; revoke it when the image leaves the composer. */
  url: string;
}

/** An image read for sending: the upload for the host and the preview for the transcript. */
export interface OutgoingImage {
  label: string;
  mime: string;
  name: string | null;
  size: number;
  /** `data:<mime>;base64,…` */
  data_url: string;
}

export function isAllowedImage(file: File): boolean {
  return IMAGE_TYPES.includes(file.type);
}

/** The image files of a paste (other files are left out). */
export function imageFilesOf(data: DataTransfer | null | undefined): File[] {
  return filesOf(data).filter(isAllowedImage);
}

/** Every file of a paste. */
function filesOf(data: DataTransfer | null | undefined): File[] {
  if (!data) return [];
  const files: File[] = [];
  if (data.items && data.items.length > 0) {
    for (const item of Array.from(data.items)) {
      if (item.kind !== "file") continue;
      const file = item.getAsFile();
      if (file) files.push(file);
    }
  }
  if (files.length === 0 && data.files) files.push(...Array.from(data.files));
  return files;
}

function megabytes(bytes: number): string {
  return `${Math.round(bytes / (1024 * 1024))} MB`;
}

/** Matches `[image 1]` … `[image 999]` (without leading zeros) in message or draft text. */
export const IMAGE_REF_PATTERN = /\[(image [1-9]\d{0,2})\]/g;

export type DraftToken =
  | { kind: "text"; text: string; start: number; end: number }
  | { kind: "image"; label: string; raw: string; start: number; end: number };

/**
 * Splits `text` into plain text and `[image N]` tokens whose labels are present in
 * `attachedLabels`. Any `[image N]` that does not match an attached image stays plain text.
 */
export function tokenizeImageRefs(text: string, attachedLabels: ReadonlySet<string>): DraftToken[] {
  if (attachedLabels.size === 0 || !text.includes("[image ")) {
    return text.length > 0 ? [{ kind: "text", text, start: 0, end: text.length }] : [];
  }
  const tokens: DraftToken[] = [];
  let cursor = 0;
  for (const match of text.matchAll(IMAGE_REF_PATTERN)) {
    const raw = match[0];
    const label = match[1];
    const index = match.index;
    if (!attachedLabels.has(label)) continue;
    if (index > cursor) {
      tokens.push({ kind: "text", text: text.slice(cursor, index), start: cursor, end: index });
    }
    tokens.push({ kind: "image", label, raw, start: index, end: index + raw.length });
    cursor = index + raw.length;
  }
  if (cursor < text.length) {
    tokens.push({ kind: "text", text: text.slice(cursor), start: cursor, end: text.length });
  }
  return tokens;
}

/** `image 1 · shot.png, 2 KB` (or `image 1 · 2 KB` without a file name). */
export function describeDraftImage(image: DraftImage): string {
  const name = image.file.name ? `${image.file.name}, ` : "";
  return `${image.label} · ${name}${formatSize(image.file.size)}`;
}

/** `123 KB`, `1.4 MB`. */
export function formatSize(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.ceil(bytes / 1024)} KB`;
  return `${bytes} B`;
}

/**
 * Which of `files` can join a draft that has `already` images: allowed types, at most
 * {@link MAX_IMAGE_BYTES} each, at most {@link MAX_IMAGES_PER_MESSAGE} in all. `error` says
 * why the others were left out.
 */
export function acceptImages(already: number, files: File[]): { accepted: File[]; error: string | null } {
  const problems: string[] = [];
  const accepted: File[] = [];
  for (const file of files) {
    const name = file.name || "the image";
    if (!isAllowedImage(file)) {
      problems.push(`${name} is not a PNG, JPEG, GIF or WebP image`);
    } else if (file.size > MAX_IMAGE_BYTES) {
      problems.push(`${name} is larger than ${megabytes(MAX_IMAGE_BYTES)}`);
    } else if (already + accepted.length >= MAX_IMAGES_PER_MESSAGE) {
      problems.push(`a message can have at most ${MAX_IMAGES_PER_MESSAGE} images`);
      break;
    } else {
      accepted.push(file);
    }
  }
  return { accepted, error: problems.length > 0 ? `Not attached: ${problems.join("; ")}.` : null };
}

/**
 * Puts `insert` in place of the selection `start`–`end` of `text`, with a space on each side
 * where it would touch other text. `caret` is just after the inserted text.
 */
export function insertAtSelection(
  text: string,
  start: number,
  end: number,
  insert: string,
): { text: string; caret: number } {
  const from = Math.max(0, Math.min(start, text.length));
  const to = Math.max(from, Math.min(end, text.length));
  const before = text.slice(0, from);
  const after = text.slice(to);
  const lead = before.length > 0 && !/\s$/.test(before) ? " " : "";
  const trail = after.length > 0 && !/^\s/.test(after) ? " " : "";
  const middle = `${lead}${insert}${trail}`;
  return { text: `${before}${middle}${after}`, caret: before.length + lead.length + insert.length };
}

/** Removes the first `[label]` token from `text`, with one space next to it. */
export function removeToken(text: string, label: string): string {
  const token = `[${label}]`;
  const at = text.indexOf(token);
  if (at < 0) return text;
  let before = text.slice(0, at);
  let after = text.slice(at + token.length);
  if (after.startsWith(" ")) after = after.slice(1);
  else if (before.endsWith(" ") && (after.length === 0 || /^\s/.test(after))) before = before.slice(0, -1);
  return `${before}${after}`;
}

/** A thumbnail URL for `file`, or `""` where the browser has none (tests). */
export function objectUrlOf(file: Blob): string {
  return typeof URL.createObjectURL === "function" ? URL.createObjectURL(file) : "";
}

export function revokeObjectUrl(url: string): void {
  if (url && typeof URL.revokeObjectURL === "function") URL.revokeObjectURL(url);
}

/** Reads `file` as a `data:` URL. */
export function readAsDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ""));
    reader.onerror = () => reject(reader.error ?? new Error("the image could not be read"));
    reader.readAsDataURL(file);
  });
}

/** Reads a composer image for sending. */
export async function outgoingImage(image: DraftImage): Promise<OutgoingImage> {
  return {
    label: image.label,
    mime: image.file.type,
    name: image.file.name || null,
    size: image.file.size,
    data_url: await readAsDataUrl(image.file),
  };
}

/** The image of a message sent from this pane, read back for Retry. */
export function outgoingFromAttachment(attachment: ChatAttachment): OutgoingImage | null {
  if (!attachment.preview_url) return null;
  return {
    label: attachment.label,
    mime: attachment.mime,
    name: attachment.name ?? null,
    size: attachment.size,
    data_url: attachment.preview_url,
  };
}

/** What `chat_send_message` takes for an image. */
export function uploadOf(image: OutgoingImage): ChatAttachmentUpload {
  const comma = image.data_url.indexOf(",");
  return {
    mime: image.mime,
    bytes_base64: comma >= 0 ? image.data_url.slice(comma + 1) : "",
    name: image.name,
    label: image.label,
  };
}

/** How the transcript shows an image of a message sent from this pane. */
export function localAttachmentOf(image: OutgoingImage): ChatAttachment {
  return {
    label: image.label,
    mime: image.mime,
    size: image.size,
    name: image.name,
    preview_url: image.data_url,
  };
}
