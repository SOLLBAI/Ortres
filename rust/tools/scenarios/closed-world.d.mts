export function closeWorld(options?: {
  readonly folder?: string;
  readonly user?: string;
  readonly identity?: boolean;
}): { readonly root: string; readonly programs: string; readonly refused: string };
export function takeRefused(): ReadonlyArray<string>;
