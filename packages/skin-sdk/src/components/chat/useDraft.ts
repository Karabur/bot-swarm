import { useReducer } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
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
 * has not sent. The app keeps each draft while it runs: go to another place and back, and the
 * text is still there. The functions keep the key they were made for, so an answer of the host
 * that arrives later changes the right draft.
 */
export function useDraft(key: string): DraftApi {
  const client = useSkinClient();
  const [, refresh] = useReducer((n: number) => n + 1, 0);
  let drafts = draftsByClient.get(client);
  if (!drafts) {
    drafts = new Map();
    draftsByClient.set(client, drafts);
  }
  const store = drafts;
  const read = (): Draft => store.get(key) ?? EMPTY;
  const write = (change: Partial<Draft>): void => {
    store.set(key, { ...read(), ...change });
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
