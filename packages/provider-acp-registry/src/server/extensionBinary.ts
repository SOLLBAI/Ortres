// `publisher.name-1.2.3` or `publisher.name-1.2.3-win32-x64`, the folder an editor
// extension version unpacks into under `<editor>/extensions`.
const EXTENSION_FOLDER = /^([a-z0-9][\w-]*\.[a-z0-9][\w-]*?)-(\d+(?:\.\d+)*)(-[a-z0-9_-]+)?$/i;

const compareVersions = (a: string, b: string): number => {
  const left = a.split(".").map(Number);
  const right = b.split(".").map(Number);
  for (let index = 0; index < Math.max(left.length, right.length); index += 1) {
    const difference = (left[index] ?? 0) - (right[index] ?? 0);
    if (difference !== 0) return difference;
  }
  return 0;
};

/**
 * Where a binary inside an editor extension's versioned folder lives in the other installed
 * versions of that extension, newest first. An editor updates an extension into a new folder and
 * deletes the old one, so a path saved before the update no longer exists (SOLLBAI/Ortres#1042).
 * Returns nothing when `command` is not inside such a folder.
 */
export function updatedExtensionBinaryCandidates(
  command: string,
  readFolders: (extensionsDirectory: string) => ReadonlyArray<string>,
): ReadonlyArray<string> {
  const location = extensionLocation(command);
  if (location === undefined) return [];
  const { separator, extensionsDirectory, extensionId, version, platform, rest } = location;
  return readFolders(extensionsDirectory)
    .flatMap((folder) => {
      const match = EXTENSION_FOLDER.exec(folder);
      if (match === null) return [];
      const [, id, candidateVersion, candidatePlatform = ""] = match;
      return id!.toLowerCase() === extensionId.toLowerCase() &&
        candidatePlatform.toLowerCase() === platform.toLowerCase() &&
        candidateVersion !== version
        ? [{ folder, version: candidateVersion! }]
        : [];
    })
    .toSorted((a, b) => compareVersions(b.version, a.version))
    .map(({ folder }) => [extensionsDirectory, folder, ...rest].join(separator));
}

/** The `extensions` folder holding `command`'s extension version, if it is inside one. */
export function extensionLocation(command: string) {
  const separator = command.includes("\\") ? "\\" : "/";
  const segments = command.split(/[\\/]/);
  const folderIndex = segments.findIndex(
    (segment, index) =>
      index > 0 &&
      segments[index - 1]!.toLowerCase() === "extensions" &&
      EXTENSION_FOLDER.test(segment),
  );
  if (folderIndex < 0 || folderIndex === segments.length - 1) return undefined;
  const [, extensionId, version, platform = ""] = EXTENSION_FOLDER.exec(segments[folderIndex]!)!;
  return {
    separator,
    extensionsDirectory: segments.slice(0, folderIndex).join(separator),
    extensionId: extensionId!,
    version: version!,
    platform,
    rest: segments.slice(folderIndex + 1),
  };
}
