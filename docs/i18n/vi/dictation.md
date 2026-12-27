# Đọc chính tả

Bạn nói, Zode viết lời nói vào chỗ con trỏ: trong trình soạn thảo, tab agent,
terminal hay bất kỳ ô nhập chữ nào khác của cửa sổ dự án. Zode không bao giờ
nhấn Enter thay bạn, nên chưa có gì được gửi hay chạy cho đến khi chính bạn
làm việc đó.

## Cách dùng

Nhấn `ctrl-alt-shift-v` (`dictation: toggle` trong bảng lệnh).

- **Giữ** phím tắt để nói, thả ra thì dừng. Nếu bạn thả ra khi Zode chưa kịp nghe
  thì nó không nghe nữa.
- **Nhấn một cái** để Zode nghe tiếp, nhấn lần nữa thì dừng.
- Nhấn `escape` để bỏ những gì vừa nói. Không có gì được viết ra.

Trong lúc nghe, thanh trạng thái báo cho bạn biết và hiện lời nói ngay khi có,
nếu bộ nhận dạng trả lời trong lúc bạn nói. Chữ được viết vào khi bạn dừng. Bạn
cũng có thể bấm chuột vào mục trên thanh trạng thái để dừng. Nếu bạn đã ẩn
thanh trạng thái, Zode hiện thông báo rằng nó đang nghe.

Zode cũng ngừng nghe sau 5 phút, và khi bạn chuyển sang cửa sổ khác. Cả hai
trường hợp, những gì đã nói vẫn được viết vào.

Chữ chỉ đi vào đúng ô nơi bạn bắt đầu. Nếu lúc có kết quả mà con trỏ đã sang ô
khác của cửa sổ, Zode không viết gì và báo cho bạn.

Chữ được viết trên một dòng: xuống dòng, tab và ký tự điều khiển đều thành dấu
cách.

## Lời nói của bạn đi đâu

Lần đầu tiên, và mỗi khi âm thanh sẽ được gửi tới một nơi mới, Zode cho bạn
biết nó đi đâu và hỏi bạn có đồng ý không. Chưa đồng ý thì micrô vẫn đóng.
Nếu lúc đó bạn đang giữ phím tắt, đồng ý xong hãy giữ lại lần nữa.

Micrô chỉ mở trong lúc Zode nghe. Âm thanh chỉ nằm trong bộ nhớ, không bao giờ
lưu thành tệp. Cả âm thanh lẫn chữ đều không được ghi vào log.

### Nhận dạng giọng nói của macOS

Trên macOS, Zode mặc định dùng bộ nhận dạng giọng nói của hệ thống. Nếu macOS
nhận dạng được ngôn ngữ của bạn ngay trên máy thì âm thanh không rời khỏi Mac.
Nếu không, macOS gửi âm thanh cho Apple, và Zode hỏi bạn trước.

macOS sẽ hỏi quyền dùng micrô và quyền nhận dạng giọng nói. Nếu lỡ từ chối, bạn
cấp lại trong **System Settings → Privacy & Security**, ở mục **Microphone** và
**Speech Recognition**.

Bộ nhận dạng này chỉ chạy với bản Zode đã cài đặt. Bản chạy thẳng từ mã nguồn
không xin được quyền nhận dạng giọng nói; khi đó hãy dùng dịch vụ chép lời.

### Dịch vụ chép lời

Trên Linux và Windows, và cả trên macOS nếu bạn chọn, Zode gửi âm thanh tới một
dịch vụ có API chép lời tương thích OpenAI. Zode không tải về và cũng không kèm
theo mô hình nào. Bạn chưa thiết lập dịch vụ thì không có gì được gửi đi:

1. Đặt địa chỉ dịch vụ (đến hết phần phiên bản) và tên mô hình:

   ```json [settings]
   {
     "dictation": {
       "engine": "service",
       "service_address": "https://api.openai.com/v1",
       "service_model": "whisper-1"
     }
   }
   ```

2. Chạy `dictation: set api key` trong bảng lệnh rồi dán khoá của bạn vào. Khoá
   nằm trong keychain của hệ thống, không bao giờ nằm trong `settings.json`, và
   chỉ dùng cho đúng địa chỉ ở trên. Đổi địa chỉ thì Zode hỏi lại khoá chứ
   không gửi khoá cũ đi.

Địa chỉ phải bắt đầu bằng `https://`. Máy chủ chạy trên chính máy bạn được dùng
`http://localhost` và không cần khoá. Âm thanh được gửi một lần khi bạn dừng,
nên trong lúc nói chưa có chữ nào hiện ra.

## Cài đặt

Tất cả nằm ở phần **Dictation**, trang General của cửa sổ Settings.

| Cài đặt                     | Mặc định      | Ý nghĩa                                                                                              |
| --------------------------- | ------------- | ---------------------------------------------------------------------------------------------------- |
| `dictation.engine`          | `"automatic"` | `"automatic"`, `"system"` (chỉ macOS) hoặc `"service"`. Chế độ tự động dùng bộ của hệ thống ở macOS. |
| `dictation.language`        | `""`          | Ngôn ngữ bạn nói, ví dụ `"vi-VN"`. Để trống thì theo hệ thống.                                       |
| `dictation.microphone`      | `""`          | Tên micrô như hệ thống hiển thị. Để trống thì theo cài đặt âm thanh đầu vào, hoặc micrô mặc định.    |
| `dictation.service_address` | `""`          | Địa chỉ dịch vụ chép lời.                                                                            |
| `dictation.service_model`   | `"whisper-1"` | Mô hình dịch vụ dùng để chép lời.                                                                    |

Các cài đặt này chỉ được đọc từ tệp cài đặt của riêng bạn. Một dự án không thể
đổi nơi lời nói của bạn được gửi tới.

Muốn dùng phím tắt khác, hãy gán `dictation::Toggle` trong
[keymap](./key-bindings.md#user-keymaps) của bạn.
