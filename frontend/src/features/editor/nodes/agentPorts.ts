import type { Locale } from "@/i18n";
import type { PortDefinition } from "@/types/flow";

export function agentPortLabel(
  type: string,
  port: PortDefinition,
  locale: Locale,
) {
  if (locale !== "vi" || (type !== "ai-agent" && type !== "llm")) {
    return port.name;
  }
  switch (port.id) {
    case "input":
      return "Đầu vào";
    case "response":
      return "Phản hồi";
    case "tool_call":
      return "Gọi công cụ";
    case "error":
      return "Lỗi";
    default:
      return port.name;
  }
}
