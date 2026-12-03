/**
 * An avatar is an image when it is a data, http or blob source; anything else is
 * rendered as emoji or text.
 */
export function isImageAvatar(avatar: string): boolean {
  return /^(data:image\/|https?:\/\/|blob:)/iu.test(avatar.trim());
}
