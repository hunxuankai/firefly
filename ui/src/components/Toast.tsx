import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";

export type ToastKind = "success" | "error" | "info";

export interface ToastItem {
  id: number;
  kind: ToastKind;
  message: string;
}

export type NotifyFn = (message: string, kind?: ToastKind) => void;

interface ToastStackProps {
  toasts: ToastItem[];
  onDismiss: (id: number) => void;
}

export function ToastStack({ toasts, onDismiss }: ToastStackProps) {
  if (toasts.length === 0) return null;

  return (
    <div
      className="pointer-events-none fixed right-4 bottom-4 z-50 flex max-w-sm flex-col gap-2"
      aria-live="polite"
    >
      {toasts.map((toast) => {
        const styles =
          toast.kind === "success"
            ? "border-emerald-500/30 bg-white/95 text-zinc-900 dark:bg-[#171b23]/95 dark:text-zinc-100"
            : toast.kind === "error"
              ? "border-rose-500/35 bg-white/95 text-zinc-900 dark:bg-[#1b1418]/95 dark:text-rose-100"
              : "border-amber-500/30 bg-white/95 text-zinc-900 dark:bg-[#171b23]/95 dark:text-zinc-100";

        const Icon =
          toast.kind === "success"
            ? CheckCircle2
            : toast.kind === "error"
              ? AlertCircle
              : Info;

        const iconColor =
          toast.kind === "success"
            ? "text-emerald-500"
            : toast.kind === "error"
              ? "text-rose-500"
              : "text-amber-500";

        return (
          <div
            key={toast.id}
            role="status"
            className={`pointer-events-auto flex items-start gap-2.5 rounded-lg border px-3 py-2.5 text-xs shadow-lg backdrop-blur-md transition-all ${styles}`}
          >
            <Icon className={`mt-0.5 h-4 w-4 shrink-0 ${iconColor}`} />
            <span className="flex-1 leading-relaxed break-words">{toast.message}</span>
            <button
              type="button"
              onClick={() => onDismiss(toast.id)}
              className="rounded p-0.5 text-zinc-400 hover:bg-zinc-200/60 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              aria-label="关闭提示"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        );
      })}
    </div>
  );
}
