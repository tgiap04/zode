---
title: Extension Panels and File Views
description: "Use the panels and file views that Zode extensions add, and know what they can and cannot do."
---

# Bảng và khung xem file của extension {#extension-panels}

Extension có thể thêm bảng (panel) riêng vào dock, và thêm cách hiển thị riêng
cho một loại file. Extension cho biết cần hiện gì, còn Zode vẽ ra theo đúng kiểu
của cả ứng dụng.

## Bảng {#panels}

Bảng nằm ở dock trái, phải hoặc dưới, do extension chọn. Nếu một dock có nhiều
bảng, mỗi bảng là một thẻ ở phía trên. Rê chuột lên thẻ để biết nó đến từ
extension nào.

Bấm nút của bảng, hoặc chạy một trong các lệnh sau từ bảng lệnh:

- {#action zode::ToggleLeftExtensionPanels}
- {#action zode::ToggleRightExtensionPanels}
- {#action zode::ToggleBottomExtensionPanels}

Nút làm mới ở phía trên yêu cầu extension đưa nội dung mới.

## Khung xem file {#file-views}

Khi một extension có khung xem cho loại file nào, mở file loại đó sẽ hiện khung
xem thay cho trình soạn thảo. Khung này chỉ để đọc. Nếu file được sửa ở chỗ
khác, nội dung trong khung cũng đổi theo.

Bấm `Open as Text` để chuyển sang trình soạn thảo thông thường. Muốn quay lại
khung xem, đóng tab rồi mở lại file.

Khi khung xem đang mở, nhảy tới một dòng của file, ví dụ từ kết quả tìm kiếm,
sẽ dừng ở khung xem. Hãy bấm `Open as Text` trước để thấy dòng đó.

Các file sau luôn mở bằng trình soạn thảo:

- file lớn hơn 1 MB
- file khớp với cài đặt [`private_files`](../reference/all-settings.md#private-files) của bạn

Khung xem file không tự mở lại khi bạn khởi động lại Zode.

## Khi extension chậm hoặc lỗi {#slow-or-failing}

Extension có 10 giây để trả lời. Nếu quá lâu hoặc bị lỗi, bảng sẽ báo và hiện
nút `Reload` để chạy lại từ đầu. Phần còn lại của Zode và các extension khác vẫn
hoạt động bình thường.

## Extension thấy được những gì {#privacy}

- Bảng không nhận được thông tin gì về dự án chỉ vì nó đang hiện.
- Khung xem file nhận nội dung của đúng file được mở. Nó không nhận tên file hay
  bất kỳ file nào khác.
- Bảng và khung xem không cho extension chạy hay tải thêm gì. Việc đó vẫn do
  [khả năng](./capabilities.md) của extension quyết định.
- Liên kết mở trong trình duyệt của bạn. Zode chỉ mở liên kết `http` và `https`,
  và hỏi lại khi chữ của liên kết ghi một trang khác với trang nó dẫn tới.

Extension có thể lưu một ít dữ liệu cho từng dự án, ví dụ một danh sách ghi chú.
Zode xoá dữ liệu này khi bạn gỡ extension.

Muốn tự làm, xem [Phát triển bảng và khung xem file](./developing-panels.md).
