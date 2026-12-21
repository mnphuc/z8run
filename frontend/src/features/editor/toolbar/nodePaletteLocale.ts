import type { Locale } from "@/i18n";
import type { NodeDefinition } from "@/lib/nodeDefinitions";
import type { NodeCategory } from "@/types/flow";

const viCategories: Record<NodeCategory, string> = {
  input: "Đầu vào",
  process: "Xử lý",
  output: "Đầu ra",
  logic: "Điều khiển",
  data: "Dữ liệu",
  ai: "AI",
  communication: "Liên lạc",
  security: "Bảo mật",
  plugin: "Tiện ích",
};

const viNodes: Record<string, readonly [string, string]> = {
  "http-in": ["Nhận HTTP", "Nhận yêu cầu HTTP."],
  timer: ["Bộ hẹn giờ", "Kích hoạt theo khoảng thời gian."],
  webhook: ["Webhook", "Lắng nghe sự kiện webhook."],
  "cron-trigger": ["Lịch cron", "Kích hoạt workflow theo lịch cron."],
  "webhook-trigger": [
    "Kích hoạt qua webhook",
    "Nhận yêu cầu HTTP và kiểm tra xác thực.",
  ],
  function: [
    "Hàm biến đổi",
    "Biến đổi hoặc chuyển tiếp dữ liệu theo mẫu, không chạy JavaScript.",
  ],
  json: ["Biến đổi JSON", "Đọc JSON hoặc chuyển dữ liệu thành chuỗi JSON."],
  "google-sheets": [
    "Google Sheets",
    "Đọc một hoặc nhiều vùng trong bảng tính.",
  ],
  "http-request": ["Gửi yêu cầu HTTP", "Gọi API qua HTTP."],
  "facebook-pages": [
    "Trang Facebook",
    "Đọc thông tin Trang hoặc một trang bài đã đăng.",
  ],
  "github-issues": [
    "Vấn đề trên GitHub",
    "Đọc một vấn đề hoặc một trang danh sách vấn đề.",
  ],
  "google-calendar": [
    "Google Calendar",
    "Đọc một trang sự kiện trong khoảng thời gian đã đặt.",
  ],
  filter: ["Lọc dữ liệu", "Chỉ chuyển tiếp dữ liệu khớp điều kiện."],
  debug: ["Ghi nhật ký thử", "Ghi dữ liệu vào bảng gỡ lỗi."],
  "http-out": ["Trả phản hồi HTTP", "Gửi phản hồi cho yêu cầu HTTP."],
  switch: ["Rẽ nhiều nhánh", "Chọn nhánh theo điều kiện."],
  "if-else": [
    "Nếu / nếu không",
    "Kiểm tra một trường và chọn nhánh đúng hoặc sai.",
  ],
  loop: ["Lặp qua danh sách", "Gửi một thông điệp cho mỗi phần tử của mảng."],
  delay: ["Chờ", "Trì hoãn việc chuyển tiếp dữ liệu."],
  database: ["Cơ sở dữ liệu", "Thực hiện truy vấn cơ sở dữ liệu."],
  mqtt: ["MQTT", "Gửi hoặc nhận tin qua máy chủ MQTT."],
  csv: ["CSV", "Chuyển đổi giữa CSV và JSON."],
  aggregator: [
    "Tổng hợp",
    "Đếm, cộng, lấy trung bình, tìm min/max hoặc nhóm dữ liệu.",
  ],
  batch: ["Chia lô", "Chia mảng thành nhiều lô để xử lý."],
  "merge-append": [
    "Gộp hai nhánh",
    "Chờ hai nhánh đã nối, rồi gửi dữ liệu từ cổng 1 trước cổng 2.",
  ],
  "split-out": [
    "Tách phần tử",
    "Tách mảng thành từng phần tử và giữ các trường đã chọn.",
  ],
  limit: ["Giới hạn phần tử", "Giữ số phần tử đầu hoặc cuối của một mảng."],
  "remove-duplicates": [
    "Loại mục trùng lặp",
    "Giữ lần xuất hiện đầu tiên của mỗi giá trị trong một mảng.",
  ],
  mapper: [
    "Ánh xạ trường",
    "Chọn, đổi tên hoặc sắp xếp lại các trường dữ liệu.",
  ],
  sanitize: [
    "Ẩn dữ liệu nhạy cảm",
    "Xóa hoặc che token, email, số thẻ và địa chỉ IP.",
  ],
  llm: [
    "Mô hình ngôn ngữ AI",
    "Gửi dữ liệu cho mô hình ngôn ngữ; một số nhà cung cấp hỗ trợ ảnh.",
  ],
  embeddings: ["Vector hóa văn bản", "Tạo vector biểu diễn văn bản."],
  classifier: ["Phân loại", "Dùng AI để phân loại văn bản."],
  "prompt-template": ["Mẫu chỉ dẫn AI", "Điền biến vào mẫu chỉ dẫn."],
  "text-splitter": [
    "Chia đoạn văn bản",
    "Chia văn bản thành nhiều đoạn cho luồng RAG.",
  ],
  "vector-store": ["Kho vector", "Lưu và tìm vector biểu diễn dữ liệu."],
  "structured-output": [
    "Đầu ra có cấu trúc",
    "Yêu cầu AI trả dữ liệu theo lược đồ JSON.",
  ],
  summarizer: ["Tóm tắt", "Tóm tắt tài liệu dài theo từng phần rồi gộp."],
  "ai-agent": ["Trợ lý AI", "Dùng mô hình ngôn ngữ có khả năng gọi công cụ."],
  "image-gen": ["Tạo ảnh", "Tạo ảnh qua DALL-E hoặc Stability AI."],
  twilio: ["Twilio", "Gửi SMS, gọi điện hoặc tra cứu số qua Twilio."],
  whatsapp: ["WhatsApp", "Gửi tin qua WhatsApp Business API."],
  stt: ["Chuyển giọng nói thành chữ", "Chép nội dung từ âm thanh."],
  tts: ["Chuyển chữ thành giọng nói", "Đọc văn bản thành âm thanh."],
  "conversation-memory": [
    "Bộ nhớ hội thoại",
    "Lưu và truy xuất lịch sử hội thoại.",
  ],
  crm: [
    "CRM",
    "Quản lý liên hệ và cơ hội bán hàng qua HubSpot hoặc Salesforce.",
  ],
  "human-handoff": [
    "Chuyển cho nhân viên",
    "Chuyển cuộc trò chuyện cho người phụ trách.",
  ],
};

export function paletteText(
  node: NodeDefinition,
  locale: Locale,
): Readonly<{ label: string; description: string }> {
  const words =
    locale === "vi" && Object.hasOwn(viNodes, node.type)
      ? viNodes[node.type]
      : undefined;
  return words ? { label: words[0], description: words[1] } : node;
}

export function paletteCategory(
  id: NodeCategory,
  english: string,
  locale: Locale,
) {
  return locale === "vi" ? viCategories[id] : english;
}

function searchKey(value: string) {
  return value
    .normalize("NFD")
    .replace(/\p{M}/gu, "")
    .toLowerCase()
    .replaceAll("đ", "d")
    .trim();
}

export function matchesPalette(
  node: NodeDefinition,
  search: string,
  locale: Locale,
) {
  const words = paletteText(node, locale);
  const query = searchKey(search);
  return [
    node.type,
    node.label,
    node.description,
    words.label,
    words.description,
  ].some((value) => searchKey(value).includes(query));
}
