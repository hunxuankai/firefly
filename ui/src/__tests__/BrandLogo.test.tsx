import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { BrandLogo } from "../components/BrandLogo";

describe("BrandLogo", () => {
  it("renders the unified Firefly SVG icon without retrying indicator by default", () => {
    render(<BrandLogo />);

    const img = screen.getByRole("img", { name: "Firefly 萤火" });
    expect(img).toBeInTheDocument();
    expect(img).toHaveAttribute("src");
    expect(screen.queryByTitle(/正在自动重试/)).not.toBeInTheDocument();
  });

  it("renders the retrying status indicator when retryingCount is greater than zero", () => {
    render(<BrandLogo retryingCount={2} />);

    const badge = screen.getByTitle("当前有 2 个请求正在自动重试");
    expect(badge).toBeInTheDocument();
  });
});
