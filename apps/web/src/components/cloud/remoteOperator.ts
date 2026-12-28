/**
 * Names the server a remote-access address belongs to. T3 Tools runs everything under t3.codes;
 * any other host is one the build was pointed at, and must not be called theirs.
 */
export function remoteOperator(url: string): { readonly host: string; readonly t3Tools: boolean } {
  const { host, hostname } = new URL(url);
  return { host, t3Tools: hostname === "t3.codes" || hostname.endsWith(".t3.codes") };
}
