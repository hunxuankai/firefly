import { useState } from "react";
import { render, screen, fireEvent } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { SchemaForm } from "../components/SchemaForm";
import type { JsonSchemaObject } from "../types";

const autoRetrySchema: JsonSchemaObject = {
  type: "object",
  additionalProperties: false,
  properties: {
    geminiModel: {
      type: "string",
      title: "搜索模型 ID",
      description: "用于执行联网搜索的模型标识。",
      default: "gemini-4-neon",
    },
    backoffMode: {
      type: "string",
      title: "退避模式",
      description: "重试等待时间计算策略。",
      enum: ["fixed", "exponential"],
      default: "fixed",
    },
    baseDelayMs: {
      type: "integer",
      title: "基础重试等待（毫秒）",
      description: "首次重试等待时间。",
      minimum: 0,
      default: 3000,
    },
    backoffMultiplier: {
      type: "number",
      title: "指数退避倍数",
      description: "指数模式递增倍数。",
      minimum: 1,
      default: 2,
    },
    maxRetries: {
      type: ["integer", "null"],
      title: "最大重试次数",
      description: "留空（null）表示无限重试，设为 0 表示禁用。",
      minimum: 0,
      default: null,
    },
    jitter: {
      type: "boolean",
      title: "启用随机抖动（±20%）",
      description: "叠加随机抖动避免并发冲击。",
      default: false,
    },
    retryStatuses: {
      type: "array",
      title: "触发重试的 HTTP 状态码",
      description: "上游返回这些状态码时触发原样重试。",
      items: {
        type: "integer",
        minimum: 100,
        maximum: 599,
      },
      default: [429, 502, 503],
    },
    customErrorPatterns: {
      type: "array",
      title: "自定义错误正则规则",
      description: "匹配自定义错误文本。",
      items: {
        type: "string",
        minLength: 1,
      },
      default: [],
    },
  },
};

describe("SchemaForm", () => {
  it("renders Chinese titles and descriptions for all schema property types", () => {
    const onChange = vi.fn();
    render(
      <SchemaForm
        schema={autoRetrySchema}
        value={{
          geminiModel: "gemini-4-neon",
          backoffMode: "fixed",
          baseDelayMs: 3000,
          backoffMultiplier: 2,
          maxRetries: null,
          jitter: false,
          retryStatuses: [429, 502, 503],
          customErrorPatterns: ["rate_limit"],
        }}
        onChange={onChange}
      />
    );

    expect(screen.getByText("搜索模型 ID")).toBeInTheDocument();
    expect(screen.getByText("用于执行联网搜索的模型标识。")).toBeInTheDocument();
    expect(screen.getByText("退避模式")).toBeInTheDocument();
    expect(screen.getByText("基础重试等待（毫秒）")).toBeInTheDocument();
    expect(screen.getByText("指数退避倍数")).toBeInTheDocument();
    expect(screen.getByText("最大重试次数")).toBeInTheDocument();
    expect(screen.getByText("启用随机抖动（±20%）")).toBeInTheDocument();
    expect(screen.getByText("触发重试的 HTTP 状态码")).toBeInTheDocument();
    expect(screen.getByText("自定义错误正则规则")).toBeInTheDocument();
  });

  it("emits properly typed values for string, enum, integer, float, nullable integer, boolean, and arrays", () => {
    const onChange = vi.fn();
    const initialValue: Record<string, unknown> = {
      geminiModel: "gemini-4-neon",
      backoffMode: "fixed",
      baseDelayMs: 3000,
      backoffMultiplier: 2,
      maxRetries: 5,
      jitter: false,
      retryStatuses: [429, 502],
      customErrorPatterns: ["overloaded"],
    };

    const { rerender } = render(
      <SchemaForm schema={autoRetrySchema} value={initialValue} onChange={onChange} />
    );

    // 1. String update
    fireEvent.change(screen.getByLabelText("搜索模型 ID"), {
      target: { value: "gemini-2.5-flash" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ geminiModel: "gemini-2.5-flash" })
    );

    // 2. Enum update
    fireEvent.change(screen.getByLabelText("退避模式"), {
      target: { value: "exponential" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ backoffMode: "exponential" })
    );

    // 3. Integer update
    fireEvent.change(screen.getByLabelText("基础重试等待（毫秒）"), {
      target: { value: "1500" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ baseDelayMs: 1500 })
    );

    // 4. Float update
    fireEvent.change(screen.getByLabelText("指数退避倍数"), {
      target: { value: "1.5" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ backoffMultiplier: 1.5 })
    );

    // 5. Nullable integer cleared -> emits null
    fireEvent.change(screen.getByLabelText("最大重试次数"), {
      target: { value: "" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ maxRetries: null })
    );

    // 6. Nullable integer set to 0 -> emits number 0 (not null!)
    fireEvent.change(screen.getByLabelText("最大重试次数"), {
      target: { value: "0" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ maxRetries: 0 })
    );

    // 7. Boolean toggle -> emits true
    fireEvent.click(screen.getByRole("switch", { name: "启用随机抖动（±20%）" }));
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ jitter: true })
    );

    // 8. Array of integers: add a valid status code and remove one
    const statusInput = screen.getByLabelText("新增 触发重试的 HTTP 状态码");
    fireEvent.change(statusInput, { target: { value: "529" } });
    fireEvent.keyDown(statusInput, { key: "Enter" });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ retryStatuses: [429, 502, 529] })
    );

    // 9. Array of strings: add a regex pattern
    const patternInput = screen.getByLabelText("新增 自定义错误正则规则");
    fireEvent.change(patternInput, { target: { value: "too many requests" } });
    fireEvent.keyDown(patternInput, { key: "Enter" });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({
        customErrorPatterns: ["overloaded", "too many requests"],
      })
    );

    // 10. Invalid numeric input does not emit NaN
    onChange.mockClear();
    rerender(<SchemaForm schema={autoRetrySchema} value={initialValue} onChange={onChange} />);
    fireEvent.change(screen.getByLabelText("基础重试等待（毫秒）"), {
      target: { value: "not-a-number" },
    });
    expect(onChange).not.toHaveBeenCalled();

    // 11. Invalid integer array entry is ignored gracefully
    const statusInput2 = screen.getByLabelText("新增 触发重试的 HTTP 状态码");
    fireEvent.change(statusInput2, { target: { value: "abc" } });
    fireEvent.keyDown(statusInput2, { key: "Enter" });
    expect(onChange).not.toHaveBeenCalled();
  });

  it("supports incremental decimal drafts ('1.' -> '1.5'), leading '-', and backspacing non-nullable integers with clean blur snap-back", () => {
    const observed: Array<Record<string, unknown>> = [];

    function ControlledWrapper() {
      const [val, setVal] = useState<Record<string, unknown>>({
        baseDelayMs: 3000,
        backoffMultiplier: 2,
      });
      return (
        <SchemaForm
          schema={autoRetrySchema}
          value={val}
          onChange={(next) => {
            observed.push(next);
            setVal(next);
          }}
        />
      );
    }

    render(<ControlledWrapper />);

    // 1. Float input: typing "1." preserves the decimal point draft, then "1.5" emits 1.5
    const floatInput = screen.getByLabelText("指数退避倍数");
    expect(floatInput).toHaveValue("2");

    fireEvent.change(floatInput, { target: { value: "1." } });
    expect(floatInput).toHaveValue("1.");
    expect(observed).toHaveLength(0);

    fireEvent.change(floatInput, { target: { value: "1.5" } });
    expect(floatInput).toHaveValue("1.5");
    expect(observed[observed.length - 1]).toEqual(
      expect.objectContaining({ backoffMultiplier: 1.5 })
    );

    fireEvent.blur(floatInput);
    expect(floatInput).toHaveValue("1.5");

    // 2. Non-nullable integer input: backspacing all digits clears the draft and snaps back on blur
    const intInput = screen.getByLabelText("基础重试等待（毫秒）");
    expect(intInput).toHaveValue("3000");

    const countBeforeClear = observed.length;
    fireEvent.change(intInput, { target: { value: "" } });
    expect(intInput).toHaveValue("");
    expect(observed).toHaveLength(countBeforeClear);

    fireEvent.blur(intInput);
    expect(intInput).toHaveValue("3000");

    // 3. Leading "-" draft works and snaps back if left incomplete on blur, or commits when completed
    fireEvent.change(intInput, { target: { value: "-" } });
    expect(intInput).toHaveValue("-");
    expect(observed).toHaveLength(countBeforeClear);

    fireEvent.blur(intInput);
    expect(intInput).toHaveValue("3000");

    fireEvent.change(intInput, { target: { value: "" } });
    expect(intInput).toHaveValue("");
    fireEvent.change(intInput, { target: { value: "750" } });
    expect(intInput).toHaveValue("750");
    expect(observed[observed.length - 1]).toEqual(
      expect.objectContaining({ baseDelayMs: 750 })
    );
    fireEvent.blur(intInput);
    expect(intInput).toHaveValue("750");
  });
});
