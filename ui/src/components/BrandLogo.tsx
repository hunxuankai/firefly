import fireflyIconUrl from "../assets/firefly-icon.svg";

export interface BrandLogoProps {
  size?: "sm" | "md" | "lg";
  retryingCount?: number;
  className?: string;
}

const SIZE_CLASSES: Record<NonNullable<BrandLogoProps["size"]>, string> = {
  sm: "h-6 w-6",
  md: "h-8 w-8",
  lg: "h-12 w-12",
};

export function BrandLogo({
  size = "md",
  retryingCount = 0,
  className = "",
}: BrandLogoProps) {
  return (
    <div
      className={`relative inline-flex shrink-0 items-center justify-center ${SIZE_CLASSES[size]} ${className}`.trim()}
    >
      <img
        src={fireflyIconUrl}
        alt="Firefly 萤火"
        draggable={false}
        className="h-full w-full select-none drop-shadow-[0_2px_10px_rgba(245,158,11,0.28)]"
      />
      {retryingCount > 0 && (
        <span
          className="firefly-glow-dot absolute -top-0.5 -right-0.5 h-2.5 w-2.5 rounded-full bg-amber-400 ring-2 ring-white dark:ring-[#10131a]"
          title={`当前有 ${retryingCount} 个请求正在自动重试`}
        />
      )}
    </div>
  );
}
