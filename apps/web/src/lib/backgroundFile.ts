export type BackgroundFileKind = "html" | "image";

/** Classifies a chosen background file; null means it is neither HTML nor an image. */
export function backgroundFileKind(file: {
  name: string;
  type: string;
}): BackgroundFileKind | null {
  if (file.type.startsWith("image/")) return "image";
  if (file.type === "text/html" || /\.html?$/i.test(file.name)) return "html";
  return null;
}
