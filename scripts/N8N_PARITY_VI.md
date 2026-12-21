# Ma trận tương thích n8n → z8run

Mốc kiểm kê: [z8run `7c46fcb`](https://github.com/mnphuc/z8run/commit/7c46fcb786232e29bae4dcc7dd15c5723227b1a8). Mục tiêu là hành vi workflow tương đương trên runtime Rust. React vẫn là giao diện trình duyệt; Node.js có thể dùng để build hoặc kiểm thử, không phải runtime server. “Một phần” không đồng nghĩa thay thế được cả nhóm tính năng.

| Nhóm | Đã có ở mốc kiểm kê | Phần còn thiếu hoặc chưa xác nhận |
|---|---|---|
| Workflow cơ bản | Chạy tay, webhook, rẽ nhánh, JSON/CSV, phản hồi HTTP, lịch sử. | Bộ ca chuẩn cho mỗi trigger, hành vi khi thiếu dữ liệu và nhánh lỗi. |
| Dữ liệu và biểu thức | Mapper, Filter, Loop, Batch, Aggregate. | Liên kết từng item qua node, Merge đa đầu vào, biểu thức tham chiếu đa node, nhị phân. Port Sort, Split Out, Remove Duplicates theo phiên bản. |
| Nhập n8n | Audit/convert JavaScript hỗ trợ một số webhook và Edit Fields/Response; có nhánh CLI Rust riêng. | Đưa CLI Rust lên bản hiện hành; thêm hỗ trợ theo `typeVersion`, báo phần chưa hỗ trợ. Không chạy biểu thức hoặc mang theo credential khi nhập. |
| Lịch, workflow con, Wait | Cron/timer, workflow con từ đường chạy tay và webhook; lịch PostgreSQL cho một số wrapper/child opt-in. | Múi giờ/DST và Wait lưu trạng thái qua restart. Delay trong tiến trình không thay được Wait. |
| Retry và worker | Retry bản hiện tại, pin một số graph, xử lý lỗi webhook, hàng đợi PostgreSQL cho chạy tay. | Replay dữ liệu cũ theo opt-in; webhook/lịch qua queue; kiểm lease, worker chết và trùng sự kiện. |
| Editor và API | Dashboard/editor Việt–Anh, Vault, node HTTP và phân trang. | Form credential, nhập cURL thành cấu hình, chạy thực từng node (khác mock), xem/pin dữ liệu. |
| Connector | Một phần Google Sheets/Calendar, GitHub Issues, Facebook Pages. | Catalog theo dịch vụ và thao tác; hoàn tất Meta webhook/Messenger/comment trên nhánh thử; kiểm quyền, OAuth, refresh, retry và phân trang với tài khoản thử. |
| AI | AI draft riêng từng tài khoản có duyệt, LLM/Agent, worker CLI cô lập. | Kiểm riêng tạo, chạy và đề xuất sửa trên bản phát hành; không tự chạy bản nháp, không dùng log hoặc key chung. |
| Plugin và chia sẻ | WASM server; server community riêng đã thử duyệt metadata và nhập mẫu chưa công bố. | Cài/cập nhật/gỡ có quyền rõ, phiên bản và rollback; chia sẻ mẫu không kèm token; quyền chỉnh sửa chung là nhóm riêng. |
| Vận hành theo gói | Chưa đối chiếu toàn bộ. | Lập bảng riêng Community, Registered Community và gói trả phí. Không tính các tính năng trả phí là yêu cầu mặc định của Community. |

## Thứ tự triển khai

1. **Kiểm thử tương thích:** ghim bản n8n + phiên bản node, ghi mẫu đầu vào/ra và lỗi. Port phần hành vi công khai trong Rust; đối chiếu trên binary z8run. Nhập thành draft tắt, không mang token.
2. **Đường chạy cốt lõi:** ưu tiên dữ liệu nhiều item, IF/Switch/Merge, vòng lặp, webhook/response, lịch, workflow con, Wait, retry. Kiểm SQLite/PostgreSQL, Linux/Windows, restart và nhiều worker.
3. **Nhánh có thể làm song song:** connector theo từng thao tác, editor cấu hình API và thử node, AI tạo/chạy/sửa. Hồ sơ mô phỏng không thay thế kiểm thử quyền thật.
4. **Cộng đồng và vận hành:** template an toàn, kho WASM theo phiên bản, quyền cài đặt và rollback, sau đó tính năng theo gói nếu cần.

## Ca đầu tiên: Limit v1

Đích: giữ tối đa N phần tử đầu hoặc cuối của **một mảng JSON**, giữ thứ tự;
mảng rỗng vẫn rỗng, N lớn hơn số phần tử thì không cắt. Chỉ nhận N nguyên dương
đến 2³² − 1. Không mô phỏng item linking, binary hoặc tự động nhập node Limit từ n8n.

Đã dùng `rust-anything analyze` v6.3.0 trên node Limit của n8n 3.5.8. Công cụ
không bridge trực tiếp lớp async mang ngữ cảnh n8n. Bản Rust triển khai độc lập
theo hành vi quan sát được; không chứa mã n8n hay phụ thuộc Node.js lúc chạy.

Nguồn: [Rust Anything](https://github.com/erkamyaman/rust-anything),
[Limit](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.limit/),
[item linking](https://docs.n8n.io/build/work-with-data/reference-data/link-data-items/),
[Wait](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.wait/),
[giấy phép n8n](https://github.com/n8n-io/n8n/blob/master/LICENSE.md).
n8n có điều kiện sử dụng/phân phối và phần Enterprise có giấy phép riêng;
mã của n8n không được chép vào nhánh z8run này.

Tám ca trong `fixtures/n8n-limit-v1-observed.json` được ghi bằng cách chạy
phương thức Limit v1 của bản ghim với adapter chỉ cung cấp item/tham số,
không bật cả server n8n. Đối chiếu HTTP với z8run:

```sh
node scripts/smoke-limit-parity.mjs ./target/debug/z8run
```

So sánh giá trị và thứ tự, không khẳng định tương đương engine n8n, item
linking hay behavior khi không còn item. Rust unit tests kiểm riêng cấu hình
sai và dữ liệu không phải mảng.

## Split Out: mảng trong một đối tượng

Theo [tài liệu Split Out](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.splitout),
bản Rust độc lập tách một trường mảng cấp cao nhất thành từng tin riêng, đặt
phần tử vào trường chỉ định và chép các trường được chọn từ dữ liệu nguồn.
Mảng rỗng phát không tin; thiếu mảng hoặc sai kiểu báo lỗi. Giới hạn mỗi đầu
vào là 1.000 phần tử và 8 MiB dữ liệu lặp. Bộ đệm của flow vẫn có giới hạn
riêng: khi đầy, flow báo lỗi thay vì đợi một bước chưa được lên lịch.

Ca engine gửi hai đơn có cùng SKU và một đơn rỗng qua Loop → Mapper →
Split Out → Mapper; mỗi dòng còn đúng mã đơn, không có dòng từ đơn rỗng.
Mã đơn được giữ **trực tiếp trong dữ liệu**, không phải hỗ trợ [liên kết item
kiểu n8n](https://docs.n8n.io/build/work-with-data/reference-data/link-data-items/how-items-link-through-workflows.md).
Chưa có đối chiếu chạy n8n cho ca này, biểu thức tham chiếu node cũ, đường dẫn
lồng, binary, giữ tất cả trường hoặc nhập tự động Split Out.

[Merge Append](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.merge)
là bước riêng: engine hiện đưa các cạnh vào một hàng đợi cho mỗi node, chưa
chuyển tên cổng đích vào executor. Cần biết từng cổng đã kết thúc và phân biệt
cổng có kết nối nhưng rỗng với cổng chưa nối trước khi gộp theo thứ tự cổng.

## Merge Append: hai cổng đã kết nối

Bản Rust độc lập chờ hai nhánh hoàn tất, phát từng phần tử của cổng 1 rồi
cổng 2, kể cả khi nhánh 2 ngắn hơn và xong trước. Một cổng đã nối nhưng
không phát dữ liệu đóng góp 0 phần tử; mỗi cổng phải có đúng một cạnh từ
node đang bật. Kiểm tra topology diễn ra trước khi workflow thực thi.
Cách truy ngược nguồn ở ca thử là giữ mã đơn trong payload, không phải
liên kết item tổng quát.

`node scripts/smoke-merge-append.mjs ./target/debug/z8run` chạy trên API,
webhook và luồng sự kiện WebSocket thực của một server thử. Ca dùng hai đơn
trùng SKU, đảo thứ tự khai báo cạnh, nhánh có độ dài khác nhau và dữ liệu
rỗng. Chưa có trên 2 cổng, các chế độ Combine/SQL/Choose Branch, tự động
nhập Merge từ n8n hoặc đối chiếu trực tiếp với runtime n8n. Không dùng hai
webhook độc lập để cấp riêng cho hai cổng: mỗi lần webhook gọi là một lượt
chạy riêng.

## Thử riêng node trong editor

Mở một node JSON, Mapper, Limit, Split Out hoặc Remove Duplicates. Vào
**Thử node**, nhập dữ liệu JSON rồi bấm **Chạy riêng node này**. Kết quả là
phản hồi của chính bộ chạy Rust, dùng cấu hình đang chỉnh, kể cả chưa lưu.
Nếu node phát lỗi qua cổng riêng, phần xem thử hiển thị cổng đó.

Bản này không chạy các bước trước/sau, không lưu hoặc xuất bản, không tạo
lịch sử thực thi, không tra Vault và không gọi dịch vụ ngoài. Chỉ có các node
xử lý dữ liệu được nêu; HTTP/API, AI, database, plugin và node nhiều đầu
vào chưa được bật. Mô phỏng còn lại trong editor ghi rõ không chạy thật.
Đầu vào do người dùng dán, không lấy lịch sử hay tự ghim dữ liệu.

## Nối action từ khối AI Agent

Khối AI Agent hiển thị các cổng có thật: **Phản hồi**, **Gọi công cụ** và
**Lỗi**. Kéo dây sang node đã có hoặc bấm dấu cộng cạnh từng cổng để chọn
node có một đầu vào tương thích rồi nối tự động. Thao tác chỉ thay đổi bản
nháp. Cổng gọi công cụ không được coi là phản hồi khi chỉ có một dây ở
cổng phản hồi. Cổng `output` của bản nhập cũ được giữ làm bí danh phản hồi.

Đây là các nhánh đầu ra, chưa phải cổng gắn model, memory và tool subnode
giống n8n. Model và khai báo tool hiện vẫn cấu hình trong AI Agent.
