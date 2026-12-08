import { useCallback, useState } from "react";
import type { CodexProcessInfo } from "../types";
import { invokeBackend, isTauriRuntime } from "../lib/platform";

interface KillCodexProcessesResult {
  targeted_count: number;
  killed_pids: number[];
  failed_pids: number[];
  reopen_token?: string | null;
  cli_resume_token?: string | null;
  cli_resume_skipped?: number;
  close_error?: string | null;
}

interface UseForceCloseCodexProcessesOptions {
  processCount: number;
  checkProcesses: () => Promise<CodexProcessInfo | null>;
  showToast: (message: string, isError?: boolean) => void;
  formatError: (err: unknown) => string;
}

export function useForceCloseCodexProcesses({
  processCount,
  checkProcesses,
  showToast,
  formatError,
}: UseForceCloseCodexProcessesOptions) {
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);
  const setForceCloseConfirmOpen = useCallback((open: boolean) => {
    setCloseError(null);
    setConfirmOpen(open);
  }, []);
  const [isForceClosing, setIsForceClosing] = useState(false);

  const closeCodexProcesses = useCallback(async (
    reopenDesktop = false,
    forceClose = false,
    captureCliResume = false,
  ) => {
    try {
      setIsForceClosing(true);
      setCloseError(null);

      const result = await invokeBackend<KillCodexProcessesResult>(
        "kill_codex_processes",
        { reopenDesktop, forceClose, disconnectCli: isTauriRuntime(), captureCliResume }
      );
      const latestProcessInfo = await checkProcesses();
      const remainingCount = latestProcessInfo?.count ?? processCount;
      const closedCount = Math.max(0, processCount - remainingCount);

      if (result.close_error && !latestProcessInfo?.can_switch) {
        setCloseError(result.close_error);
      } else if (!latestProcessInfo) {
        setCloseError("Could not verify that Codex closed. Please retry.");
      } else if (result.targeted_count === 0) {
        showToast("No running Codex processes found.");
      } else if (remainingCount === 0) {
        showToast(
          `${forceClose ? "Force closed" : "Closed"} ${processCount} Codex session${
            processCount === 1 ? "" : "s"
          }.`
        );
      } else if (closedCount > 0) {
        showToast(
          `${forceClose ? "Force closed" : "Closed"} ${closedCount}/${processCount} Codex sessions. ${remainingCount} still running.`,
          true
        );
      } else {
        showToast(
          `Could not ${forceClose ? "force close" : "gracefully close"} ${remainingCount} Codex session${
            remainingCount === 1 ? "" : "s"
          }.`,
          true
        );
      }

      if (!result.close_error && latestProcessInfo && !latestProcessInfo.can_switch) {
        setCloseError(`${remainingCount} Codex session(s) are still open. Close them and retry.`);
      }
      return {
        processInfo: latestProcessInfo,
        reopenToken: result.reopen_token ?? null,
        cliResumeToken: result.cli_resume_token ?? null,
        cliResumeSkipped: result.cli_resume_skipped ?? 0,
      };
    } catch (err) {
      console.error("Failed to close Codex processes:", err);
      setCloseError(formatError(err));
      return null;
    } finally {
      setIsForceClosing(false);
    }
  }, [checkProcesses, formatError, processCount, showToast]);

  return {
    forceCloseConfirmOpen: confirmOpen,
    setForceCloseConfirmOpen,
    closeError,
    setCloseError,
    isForceClosingCodex: isForceClosing,
    closeCodexProcesses,
  };
}
