import { useId, useState } from "react";
import { Plus, X } from "lucide-react";
import type { JsonSchemaObject, JsonSchemaProperty } from "../types";

export interface SchemaFormProps {
  schema: JsonSchemaObject | null | undefined;
  value: Record<string, unknown>;
  onChange: (next: Record<string, unknown>) => void;
  disabled?: boolean;
  compact?: boolean;
}

function getPrimaryType(prop: JsonSchemaProperty): {
  kind: "string" | "number" | "integer" | "boolean" | "array" | "object";
  nullable: boolean;
} {
  const raw = prop.type;
  if (Array.isArray(raw)) {
    const nullable = raw.includes("null");
    const nonNull = raw.find((t) => t !== "null") ?? "string";
    return {
      kind: normalizeKind(nonNull),
      nullable,
    };
  }
  return {
    kind: normalizeKind(raw ?? "string"),
    nullable: false,
  };
}

function normalizeKind(
  t: string
): "string" | "number" | "integer" | "boolean" | "array" | "object" {
  switch (t) {
    case "integer":
      return "integer";
    case "number":
      return "number";
    case "boolean":
      return "boolean";
    case "array":
      return "array";
    case "object":
      return "object";
    default:
      return "string";
  }
}

interface ArrayEditorProps {
  id: string;
  label: string;
  itemType: "integer" | "number" | "string";
  items: unknown[];
  min?: number;
  max?: number;
  disabled?: boolean;
  onChange: (next: unknown[]) => void;
}

function ArrayFieldEditor({
  id,
  label,
  itemType,
  items,
  min,
  max,
  disabled,
  onChange,
}: ArrayEditorProps) {
  const [draft, setDraft] = useState("");
  const [hint, setHint] = useState<string | null>(null);

  const commitDraft = () => {
    const trimmed = draft.trim();
    if (!trimmed) return;

    if (itemType === "integer" || itemType === "number") {
      const parsed =
        itemType === "integer"
          ? /^-?\d+$/.test(trimmed)
            ? Number.parseInt(trimmed, 10)
            : Number.NaN
          : Number(trimmed);
      if (!Number.isFinite(parsed)) {
        setHint(itemType === "integer" ? "请输入有效整数" : "请输入有效数字");
        return;
      }
      if (min !== undefined && parsed < min) {
        setHint(`不能小于 ${min}`);
        return;
      }
      if (max !== undefined && parsed > max) {
        setHint(`不能大于 ${max}`);
        return;
      }
      if (items.includes(parsed)) {
        setDraft("");
        setHint(null);
        return;
      }
      onChange([...items, parsed]);
      setDraft("");
      setHint(null);
      return;
    }

    if (!items.includes(trimmed)) {
      onChange([...items, trimmed]);
    }
    setDraft("");
    setHint(null);
  };

  const removeAt = (idx: number) => {
    onChange(items.filter((_, i) => i !== idx));
  };

  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap gap-1.5">
        {items.length === 0 ? (
          <span className="text-[11px] text-zinc-400 dark:text-zinc-500">暂无条目</span>
        ) : (
          items.map((entry, idx) => (
            <span
              key={`${String(entry)}-${idx}`}
              className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-zinc-100/80 px-2 py-0.5 font-mono text-[11px] text-zinc-800 dark:border-zinc-700/80 dark:bg-zinc-800/80 dark:text-zinc-200"
            >
              <span>{String(entry)}</span>
              {!disabled && (
                <button
                  type="button"
                  onClick={() => removeAt(idx)}
                  className="rounded text-zinc-400 hover:text-rose-500"
                  aria-label={`移除 ${String(entry)}`}
                >
                  <X className="h-3 w-3" />
                </button>
              )}
            </span>
          ))
        )}
      </div>

      {!disabled && (
        <div className="flex items-center gap-1.5">
          <input
            id={id}
            type="text"
            value={draft}
            aria-label={`新增 ${label}`}
            placeholder={
              itemType === "integer" || itemType === "number"
                ? "输入数字后按回车添加，例如 429"
                : "输入内容后按回车添加"
            }
            onChange={(e) => {
              setDraft(e.target.value);
              if (hint) setHint(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                commitDraft();
              }
            }}
            className="h-7 flex-1 rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-100 dark:placeholder:text-zinc-500"
          />
          <button
            type="button"
            onClick={commitDraft}
            className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-zinc-700 dark:bg-zinc-800/70 dark:text-zinc-300 dark:hover:text-amber-300"
          >
            <Plus className="h-3 w-3" />
            添加
          </button>
        </div>
      )}
      {hint && <p className="text-[11px] text-rose-500">{hint}</p>}
    </div>
  );
}

export function SchemaForm({
  schema,
  value,
  onChange,
  disabled = false,
  compact = false,
}: SchemaFormProps) {
  const formId = useId();
  const [numericDrafts, setNumericDrafts] = useState<Record<string, string>>({});
  const properties = schema?.properties ?? {};
  const keys = Object.keys(properties);

  if (keys.length === 0) {
    return (
      <div className="rounded-md border border-dashed border-zinc-200 px-3 py-3 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
        该插件无需额外配置参数
      </div>
    );
  }

  const updateKey = (key: string, nextVal: unknown) => {
    onChange({
      ...value,
      [key]: nextVal,
    });
  };

  const clearNumericDraft = (key: string) => {
    setNumericDrafts((prev) => {
      if (!(key in prev)) return prev;
      const next = { ...prev };
      delete next[key];
      return next;
    });
  };

  return (
    <div className={compact ? "space-y-3" : "space-y-3.5"}>
      {keys.map((key) => {
        const prop = properties[key];
        const { kind, nullable } = getPrimaryType(prop);
        const label = prop.title || key;
        const fieldId = `${formId}-${key}`;
        const rawVal = value[key] !== undefined ? value[key] : prop.default;

        // 1. Boolean -> crisp switch control
        if (kind === "boolean") {
          const checked = Boolean(rawVal);
          return (
            <div
              key={key}
              className="flex items-start justify-between gap-4 rounded-lg border border-zinc-200/80 bg-zinc-50/60 px-3 py-2.5 dark:border-zinc-800/80 dark:bg-[#0f1218]"
            >
              <div className="min-w-0 flex-1">
                <label
                  htmlFor={fieldId}
                  className="block cursor-pointer text-xs font-medium text-zinc-900 dark:text-zinc-100"
                >
                  {label}
                </label>
                {prop.description && (
                  <p className="mt-0.5 text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                    {prop.description}
                  </p>
                )}
              </div>
              <button
                id={fieldId}
                type="button"
                role="switch"
                aria-checked={checked}
                aria-label={label}
                disabled={disabled}
                onClick={() => updateKey(key, !checked)}
                className={`relative mt-0.5 inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-amber-500/40 disabled:opacity-50 ${
                  checked
                    ? "bg-amber-500"
                    : "bg-zinc-300 dark:bg-zinc-700"
                }`}
              >
                <span
                  className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                    checked ? "translate-x-4.5" : "translate-x-0.5"
                  }`}
                />
              </button>
            </div>
          );
        }

        // 2. Enum -> styled select
        if (Array.isArray(prop.enum) && prop.enum.length > 0) {
          const currentStr = rawVal === null || rawVal === undefined ? "" : String(rawVal);
          return (
            <div key={key} className="space-y-1">
              <div className="flex items-center justify-between gap-2">
                <label
                  htmlFor={fieldId}
                  className="text-xs font-medium text-zinc-900 dark:text-zinc-100"
                >
                  {label}
                </label>
                <span className="font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
                  {key}
                </span>
              </div>
              <select
                id={fieldId}
                aria-label={label}
                disabled={disabled}
                value={currentStr}
                onChange={(e) => {
                  const selected = prop.enum?.find((opt) => String(opt) === e.target.value);
                  updateKey(key, selected !== undefined ? selected : e.target.value);
                }}
                className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 text-xs text-zinc-900 focus:border-amber-500 focus:outline-none disabled:opacity-50 dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-100"
              >
                {prop.enum.map((opt) => (
                  <option key={String(opt)} value={String(opt)}>
                    {String(opt)}
                  </option>
                ))}
              </select>
              {prop.description && (
                <p className="text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                  {prop.description}
                </p>
              )}
            </div>
          );
        }

        // 3. Number / Integer (with nullable support)
        if (kind === "integer" || kind === "number") {
          const committedDisplay =
            rawVal === null || rawVal === undefined ? "" : String(rawVal);
          const displayVal =
            key in numericDrafts ? numericDrafts[key] : committedDisplay;
          return (
            <div key={key} className="space-y-1">
              <div className="flex items-center justify-between gap-2">
                <label
                  htmlFor={fieldId}
                  className="text-xs font-medium text-zinc-900 dark:text-zinc-100"
                >
                  {label}
                  {nullable && (
                    <span className="ml-1.5 rounded bg-zinc-200/70 px-1 py-0.5 text-[10px] font-normal text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400">
                      可留空
                    </span>
                  )}
                </label>
                <span className="font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
                  {key}
                </span>
              </div>
              <div className="flex items-center gap-2">
                <input
                  id={fieldId}
                  type="text"
                  inputMode={kind === "integer" ? "numeric" : "decimal"}
                  aria-label={label}
                  disabled={disabled}
                  value={displayVal}
                  placeholder={nullable ? "留空表示 null（无上限）" : undefined}
                  onChange={(e) => {
                    const rawText = e.target.value;
                    setNumericDrafts((prev) => ({ ...prev, [key]: rawText }));
                    const txt = rawText.trim();
                    if (txt === "") {
                      if (nullable) {
                        updateKey(key, null);
                      }
                      return;
                    }
                    if (kind === "integer") {
                      if (/^-?\d+$/.test(txt)) {
                        const parsed = Number.parseInt(txt, 10);
                        if (Number.isFinite(parsed)) {
                          updateKey(key, parsed);
                        }
                      }
                      return;
                    }
                    if (/^-?(?:\d+(?:\.\d+)?|\.\d+)$/.test(txt)) {
                      const parsed = Number.parseFloat(txt);
                      if (Number.isFinite(parsed)) {
                        updateKey(key, parsed);
                      }
                    }
                  }}
                  onBlur={() => clearNumericDraft(key)}
                  className="h-8 flex-1 rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 tabular-nums placeholder:font-sans placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none disabled:opacity-50 dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-100 dark:placeholder:text-zinc-500"
                />
                {nullable && rawVal !== null && rawVal !== undefined && !disabled && (
                  <button
                    type="button"
                    onClick={() => {
                      clearNumericDraft(key);
                      updateKey(key, null);
                    }}
                    className="h-8 rounded-md border border-zinc-200 px-2 text-[11px] text-zinc-500 hover:border-amber-500/40 hover:text-amber-600 dark:border-zinc-700 dark:text-zinc-400 dark:hover:text-amber-300"
                  >
                    清空
                  </button>
                )}
              </div>
              {prop.description && (
                <p className="text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                  {prop.description}
                </p>
              )}
            </div>
          );
        }

        // 4. Array of numbers/integers/strings
        if (kind === "array") {
          const itemKind = getPrimaryType(prop.items ?? { type: "string" }).kind;
          const normalizedItemKind =
            itemKind === "integer" || itemKind === "number" ? itemKind : "string";
          const currentItems = Array.isArray(rawVal) ? rawVal : [];

          return (
            <div key={key} className="space-y-1">
              <div className="flex items-center justify-between gap-2">
                <label
                  htmlFor={fieldId}
                  className="text-xs font-medium text-zinc-900 dark:text-zinc-100"
                >
                  {label}
                </label>
                <span className="font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
                  {key}
                </span>
              </div>
              <ArrayFieldEditor
                id={fieldId}
                label={label}
                itemType={normalizedItemKind}
                items={currentItems}
                min={prop.items?.minimum}
                max={prop.items?.maximum}
                disabled={disabled}
                onChange={(nextItems) => updateKey(key, nextItems)}
              />
              {prop.description && (
                <p className="text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                  {prop.description}
                </p>
              )}
            </div>
          );
        }

        // 5. Default string input
        const strVal =
          rawVal === null || rawVal === undefined ? "" : String(rawVal);
        return (
          <div key={key} className="space-y-1">
            <div className="flex items-center justify-between gap-2">
              <label
                htmlFor={fieldId}
                className="text-xs font-medium text-zinc-900 dark:text-zinc-100"
              >
                {label}
              </label>
              <span className="font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
                {key}
              </span>
            </div>
            <input
              id={fieldId}
              type="text"
              aria-label={label}
              disabled={disabled}
              value={strVal}
              onChange={(e) => {
                const next = e.target.value;
                updateKey(key, nullable && next === "" ? null : next);
              }}
              className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none disabled:opacity-50 dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-100 dark:placeholder:text-zinc-500"
            />
            {prop.description && (
              <p className="text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                {prop.description}
              </p>
            )}
          </div>
        );
      })}
    </div>
  );
}
