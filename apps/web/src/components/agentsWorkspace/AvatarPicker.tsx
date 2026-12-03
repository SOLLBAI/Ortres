import { T, useGT } from "gt-react";
import { ImagePlusIcon } from "lucide-react";
import { useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";

const AVATAR_EMOJIS = [
  "🤖",
  "🦊",
  "🐙",
  "🦉",
  "🐝",
  "🌱",
  "🎨",
  "🛠️",
  "🧪",
  "📊",
  "🚀",
  "🧠",
] as const;

const AVATAR_SIZE = 64;

/** Downscale an uploaded image so an avatar stays small enough for workspace storage. */
async function avatarFromFile(file: File): Promise<string> {
  const source = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () =>
      typeof reader.result === "string"
        ? resolve(reader.result)
        : reject(new Error("The image could not be read."));
    reader.onerror = () => reject(new Error("The image could not be read."));
    reader.readAsDataURL(file);
  });
  const image = await new Promise<HTMLImageElement>((resolve, reject) => {
    const element = new Image();
    element.onload = () => resolve(element);
    element.onerror = () => reject(new Error("The image could not be read."));
    element.src = source;
  });
  const canvas = document.createElement("canvas");
  canvas.width = AVATAR_SIZE;
  canvas.height = AVATAR_SIZE;
  const context = canvas.getContext("2d");
  if (context === null) return source;
  const scale = Math.max(AVATAR_SIZE / image.width, AVATAR_SIZE / image.height);
  const width = image.width * scale;
  const height = image.height * scale;
  context.drawImage(image, (AVATAR_SIZE - width) / 2, (AVATAR_SIZE - height) / 2, width, height);
  return canvas.toDataURL("image/png");
}

/**
 * Picks an agent or team avatar: an emoji, an uploaded image, or the default
 * initials. Clearing restores the default.
 */
export function AvatarPicker({
  name,
  color,
  value,
  onChange,
}: {
  name: string;
  color: string;
  value?: string | undefined;
  onChange: (next: string | undefined) => void;
}) {
  const gt = useGT();
  const [error, setError] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);
  return (
    <div className="grid gap-2">
      <div className="flex items-center gap-2.5">
        <AgentAvatar name={name} color={color} avatar={value} size="lg" />
        <div className="flex flex-wrap gap-1">
          {AVATAR_EMOJIS.map((emoji) => (
            <button
              key={emoji}
              type="button"
              aria-label={gt("Use {emoji} as the avatar", { emoji })}
              aria-pressed={value === emoji}
              className={cn(
                "grid size-7 place-items-center rounded-full border border-border text-base transition-colors hover:bg-accent",
                value === emoji && "border-primary/60 bg-primary/5",
              )}
              onClick={() => {
                setError(false);
                onChange(emoji);
              }}
            >
              {emoji}
            </button>
          ))}
        </div>
      </div>
      <div className="flex items-center gap-1.5">
        <input
          ref={fileRef}
          type="file"
          accept="image/*"
          className="sr-only"
          aria-label={gt("Upload an avatar image")}
          onChange={(event) => {
            const file = event.target.files?.[0];
            event.target.value = "";
            if (file === undefined) return;
            avatarFromFile(file)
              .then((data) => {
                setError(false);
                onChange(data);
              })
              .catch(() => setError(true));
          }}
        />
        <Button size="xs" variant="outline" onClick={() => fileRef.current?.click()}>
          <ImagePlusIcon className="size-3.5" />
          <T>Upload image</T>
        </Button>
        {value === undefined ? null : (
          <Button
            size="xs"
            variant="ghost"
            onClick={() => {
              setError(false);
              onChange(undefined);
            }}
          >
            <T>Clear</T>
          </Button>
        )}
      </div>
      {error ? (
        <p className="text-3xs text-destructive">
          <T>That image could not be read.</T>
        </p>
      ) : null}
    </div>
  );
}
