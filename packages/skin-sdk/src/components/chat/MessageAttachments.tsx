import { useEffect, useState, type ReactNode } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { ChatAttachment, SessionId } from "../../types.js";
import { ImageOverlay } from "../../ui/ImageOverlay.js";
import { formatSize } from "./attachments.js";

/** Stored images already read, as `data:` URLs, newest last (a small cache per window). */
const loaded = new Map<string, Promise<string>>();
const MAX_CACHED = 24;

export function loadAttachmentImage(
  client: SkinSdkClient,
  sessionId: SessionId,
  id: string,
): Promise<string> {
  const key = `${sessionId}:${id}`;
  const cached = loaded.get(key);
  if (cached) return cached;
  const request = client
    .chat_attachment_get({ session_id: sessionId, attachment_id: id })
    .then((data) => data.data_url);
  request.catch(() => loaded.delete(key));
  loaded.set(key, request);
  while (loaded.size > MAX_CACHED) {
    const oldest = loaded.keys().next().value;
    if (oldest === undefined) break;
    loaded.delete(oldest);
  }
  return request;
}

export function describeAttachment(attachment: ChatAttachment): string {
  const name = attachment.name ? `${attachment.name}, ` : "";
  return `${attachment.label} · ${name}${formatSize(attachment.size)}`;
}

function Thumbnail({
  attachment,
  sessionId,
  onOpen,
}: {
  attachment: ChatAttachment;
  sessionId?: SessionId;
  onOpen: (src: string, attachment: ChatAttachment) => void;
}): ReactNode {
  const client = useSkinClient();
  const [src, setSrc] = useState<string | undefined>(attachment.preview_url);
  const [failed, setFailed] = useState(false);
  const id = attachment.id;

  useEffect(() => {
    if (attachment.preview_url) {
      setSrc(attachment.preview_url);
      return;
    }
    if (!id || !sessionId) return;
    let live = true;
    loadAttachmentImage(client, sessionId, id).then(
      (url) => live && setSrc(url),
      () => live && setFailed(true),
    );
    return () => {
      live = false;
    };
  }, [client, sessionId, id, attachment.preview_url]);

  const label = describeAttachment(attachment);
  return (
    <button
      type="button"
      className="bs-msg-attachment"
      data-attachment-label={attachment.label}
      title={failed ? `${label} (cannot be shown)` : label}
      aria-label={`Open ${label}`}
      disabled={!src}
      onClick={() => src && onOpen(src, attachment)}
    >
      {src ? (
        <img src={src} alt={attachment.label} />
      ) : (
        <span className="bs-msg-attachment-placeholder">{attachment.label}</span>
      )}
    </button>
  );
}

/** The images of a message, as thumbnails; a click shows one full size. */
export function MessageAttachments({
  attachments,
  sessionId,
  onOpen,
}: {
  attachments: ChatAttachment[];
  sessionId?: SessionId;
  onOpen?: (src: string, attachment: ChatAttachment) => void;
}): ReactNode {
  const [open, setOpen] = useState<{ src: string; attachment: ChatAttachment } | null>(null);

  function handleOpen(src: string, attachment: ChatAttachment): void {
    if (onOpen) {
      onOpen(src, attachment);
      return;
    }
    setOpen({ src, attachment });
  }

  return (
    <>
      <div className="bs-msg-attachments" data-testid="message-attachments">
        {attachments.map((attachment, index) => (
          <Thumbnail
            key={attachment.id ?? `${attachment.label}:${index}`}
            attachment={attachment}
            sessionId={sessionId}
            onOpen={handleOpen}
          />
        ))}
      </div>
      {open && (
        <ImageOverlay
          src={open.src}
          alt={open.attachment.label}
          caption={describeAttachment(open.attachment)}
          onClose={() => setOpen(null)}
        />
      )}
    </>
  );
}
