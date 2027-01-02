import { useEffect, useReducer } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import { getUiStateStore, type UiStateStore } from "../../ui-state.js";
import { acceptImages, objectUrlOf, removeToken, revokeObjectUrl, type DraftImage } from "./attachments.js";

interface Draft {
  text: string;
  images: DraftImage[];
  /** Counts the images of this draft: their labels are `image 1`, `image 2`, … */
  imageNumber: number;
  /** Why an image was not attached or cannot be sent. */
  imageError: string | null;
}

const EMPTY: Draft = { text: "", images: [], imageNumber: 0, imageError: null };
const draftsByClient = new WeakMap<SkinSdkClient, Map<string, Draft>>();

const DRAFTS_STORAGE_KEY = "bs-drafts";
const MAX_STORED_DRAFTS = 50;
const MAX_STORED_DRAFTS_CHARS = 32 * 1024;
const DRAFT_SAVE_DEBOUNCE_MS = 150;

function readStoredDrafts(uiState: UiStateStore): Record<string, string> {
  const raw = uiState.get<unknown>(DRAFTS_STORAGE_KEY, null);
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof v === "string" && v.length > 0) out[k] = v;
  }
  return out;
}

function writeStoredDraftText(uiState: UiStateStore, key: string, text: string): void {
  const current = readStoredDrafts(uiState);
  if (!text) {
    if (!(key in current)) return;
    const { [key]: _drop, ...rest } = current;
    if (Object.keys(rest).length === 0) {
      uiState.remove(DRAFTS_STORAGE_KEY);
    } else {
      uiState.set(DRAFTS_STORAGE_KEY, rest, { debounceMs: DRAFT_SAVE_DEBOUNCE_MS });
    }
    return;
  }
  if (current[key] === text) return;
  // Move updated key to the end so eviction drops the oldest entries first.
  const { [key]: _old, ...rest } = current;
  const entries = Object.entries(rest);
  entries.push([key, text]);
  while (entries.length > MAX_STORED_DRAFTS) {
    entries.shift();
  }
  let totalChars = entries.reduce((sum, [k, v]) => sum + k.length + v.length, 0);
  while (totalChars > MAX_STORED_DRAFTS_CHARS && entries.length > 1) {
    const dropped = entries.shift();
    if (dropped) totalChars -= dropped[0].length + dropped[1].length;
  }
  uiState.set(DRAFTS_STORAGE_KEY, Object.fromEntries(entries), {
    debounceMs: DRAFT_SAVE_DEBOUNCE_MS,
  });
}

export interface DraftApi extends Draft {
  setText: (next: string | ((now: string) => string)) => void;
  setImageError: (error: string | null) => void;
  /** Adds images; returns the labels of those it took. */
  addImages: (files: File[]) => string[];
  /** Removes an image, and its `[image N]` token from the text. */
  removeImage: (key: string) => void;
  /** Drops the images. */
  clearImages: () => void;
  /** Takes the images out to send them. Their object URLs stay valid: revoke them when sent. */
  takeImages: () => DraftImage[];
  /** Puts images back that were not sent. */
  restoreImages: (images: DraftImage[]) => void;
}

/**
 * The text and the images that the user has in the message box of `key` (a chat, a page) and
 * has not sent. Unsent text drafts persist across restarts via `UiStateStore` (`bs-drafts`);
 * attached images live in memory while the app runs. The functions keep the key they were made
 * for, so an answer of the host that arrives later changes the right draft.
 */
export function useDraft(key: string): DraftApi {
  const client = useSkinClient();
  const uiState = getUiStateStore(client);
  const [, refresh] = useReducer((n: number) => n + 1, 0);
  let drafts = draftsByClient.get(client);
  if (!drafts) {
    drafts = new Map();
    draftsByClient.set(client, drafts);
  }
  const store = drafts;

  // Re-render when persisted drafts hydrate from Core on startup.
  useEffect(() => uiState.subscribe(DRAFTS_STORAGE_KEY, refresh), [uiState]);

  const read = (): Draft => {
    const inMemory = store.get(key);
    if (inMemory) return inMemory;
    const savedText = readStoredDrafts(uiState)[key];
    return savedText ? { ...EMPTY, text: savedText } : EMPTY;
  };
  const write = (change: Partial<Draft>): void => {
    const next = { ...read(), ...change };
    store.set(key, next);
    if ("text" in change) {
      writeStoredDraftText(uiState, key, next.text);
    }
    refresh();
  };

  return {
    ...read(),
    setText: (next) => write({ text: typeof next === "function" ? next(read().text) : next }),
    setImageError: (imageError) => write({ imageError }),
    addImages: (files) => {
      const { images, imageNumber } = read();
      const { accepted, error } = acceptImages(images.length, files);
      const added = accepted.map((file, index): DraftImage => {
        const number = imageNumber + index + 1;
        return { key: `img_${number}`, label: `image ${number}`, file, url: objectUrlOf(file) };
      });
      write({
        images: [...images, ...added],
        imageNumber: imageNumber + added.length,
        imageError: error,
      });
      return added.map((image) => image.label);
    },
    removeImage: (imageKey) => {
      const { images, text } = read();
      const image = images.find((i) => i.key === imageKey);
      if (!image) return;
      revokeObjectUrl(image.url);
      write({
        images: images.filter((i) => i !== image),
        text: removeToken(text, image.label),
        imageError: null,
      });
    },
    clearImages: () => {
      read().images.forEach((image) => revokeObjectUrl(image.url));
      write({ images: [], imageNumber: 0, imageError: null });
    },
    takeImages: () => {
      const { images } = read();
      write({ images: [], imageNumber: 0, imageError: null });
      return images;
    },
    restoreImages: (images) => write({ images, imageNumber: images.length }),
  };
}
