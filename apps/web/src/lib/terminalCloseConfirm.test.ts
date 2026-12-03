import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const { confirmMock, readLocalApiMock, settingsMock, hydrateMock } = vi.hoisted(() => {
  const confirmMock = vi.fn<(message: string, options?: unknown) => Promise<boolean>>();
  const readLocalApiMock = vi.fn<
    () =>
      | {
          dialogs: { confirm: (message: string, options?: unknown) => Promise<boolean> };
        }
      | undefined
  >();
  return {
    confirmMock,
    readLocalApiMock,
    settingsMock: { confirmTerminalClose: true },
    hydrateMock: vi.fn<() => Promise<void>>(),
  };
});

vi.mock("~/hooks/useSettings", () => ({
  getClientSettings: () => settingsMock,
  ensureClientSettingsHydrated: () => hydrateMock(),
}));

vi.mock("~/localApi", () => ({
  readLocalApi: () => readLocalApiMock(),
}));

import {
  closeTerminalsAfterConfirm,
  confirmTerminalClose,
  isTerminalCloseConfirmPending,
} from "./terminalCloseConfirm";

describe("terminal close confirmation", () => {
  beforeEach(() => {
    settingsMock.confirmTerminalClose = true;
    hydrateMock.mockReset();
    hydrateMock.mockResolvedValue(undefined);
    confirmMock.mockReset();
    readLocalApiMock.mockReset();
    readLocalApiMock.mockReturnValue({ dialogs: { confirm: confirmMock } });
  });

  it("closes single and multiple terminals immediately when confirmation is disabled", async () => {
    settingsMock.confirmTerminalClose = false;

    await expect(confirmTerminalClose(["Terminal 1"])).resolves.toBe(true);
    await expect(confirmTerminalClose(["Terminal 1", "Terminal 2"])).resolves.toBe(true);
    expect(confirmMock).not.toHaveBeenCalled();
    expect(isTerminalCloseConfirmPending()).toBe(false);

    settingsMock.confirmTerminalClose = true;
    confirmMock.mockResolvedValue(false);
    await expect(confirmTerminalClose(["Terminal 1"])).resolves.toBe(false);
    expect(confirmMock).toHaveBeenCalledOnce();
  });

  it("waits for the saved opt-out before closing immediately after reload", async () => {
    let finishHydration: () => void = () => undefined;
    hydrateMock.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          finishHydration = () => {
            settingsMock.confirmTerminalClose = false;
            resolve();
          };
        }),
    );

    const close = confirmTerminalClose(["Terminal 1"]);
    expect(isTerminalCloseConfirmPending()).toBe(true);
    expect(confirmMock).not.toHaveBeenCalled();

    finishHydration();
    await expect(close).resolves.toBe(true);
    expect(confirmMock).not.toHaveBeenCalled();
    expect(isTerminalCloseConfirmPending()).toBe(false);
  });

  it("asks for confirmation when saved settings cannot be loaded", async () => {
    settingsMock.confirmTerminalClose = false;
    hydrateMock.mockRejectedValue(new Error("storage unavailable"));
    confirmMock.mockResolvedValue(false);

    await expect(confirmTerminalClose(["Terminal 1"])).resolves.toBe(false);
    expect(confirmMock).toHaveBeenCalledOnce();
    expect(isTerminalCloseConfirmPending()).toBe(false);
  });

  describe("closeTerminalsAfterConfirm", () => {
    it("asks once with every label and closes when confirmed", async () => {
      confirmMock.mockResolvedValue(true);
      const close = vi.fn();

      await expect(closeTerminalsAfterConfirm(["Terminal 1", "Terminal 2"], close)).resolves.toBe(
        true,
      );
      expect(confirmMock).toHaveBeenCalledOnce();
      expect(confirmMock.mock.calls[0]![0]).toContain('"Terminal 1", "Terminal 2"');
      expect(close).toHaveBeenCalledOnce();
    });

    it("keeps everything open when the user cancels", async () => {
      confirmMock.mockResolvedValue(false);
      const close = vi.fn();

      await expect(closeTerminalsAfterConfirm(["Terminal 1", "Terminal 2"], close)).resolves.toBe(
        false,
      );
      expect(close).not.toHaveBeenCalled();
    });

    it("closes without asking when the setting is off", async () => {
      settingsMock.confirmTerminalClose = false;
      const close = vi.fn();

      await expect(closeTerminalsAfterConfirm(["Terminal 1", "Terminal 2"], close)).resolves.toBe(
        true,
      );
      expect(confirmMock).not.toHaveBeenCalled();
      expect(close).toHaveBeenCalledOnce();
    });

    it("closes without asking when there is no terminal", async () => {
      const close = vi.fn();

      await expect(closeTerminalsAfterConfirm([], close)).resolves.toBe(true);
      expect(confirmMock).not.toHaveBeenCalled();
      expect(close).toHaveBeenCalledOnce();
    });
  });

  it("clears pending state and resolves false when the dialog rejects", async () => {
    let reject: (reason?: unknown) => void = () => undefined;
    confirmMock.mockImplementation(
      () =>
        new Promise<boolean>((_resolve, rejectPromise) => {
          reject = rejectPromise;
        }),
    );

    const confirmation = confirmTerminalClose(["Terminal 1"]);
    expect(isTerminalCloseConfirmPending()).toBe(true);

    await hydrateMock.mock.results[0]!.value;
    reject(new Error("dialog failed"));
    await expect(confirmation).resolves.toBe(false);
    expect(isTerminalCloseConfirmPending()).toBe(false);
  });
});
