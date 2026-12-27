---
title: Jira và Linear
description: Đọc, sửa và tạo issue Jira, Linear ngay trong tab Issues, kết nối thẳng từ máy của bạn tới dịch vụ.
---

# Jira và Linear

Tab Issues hiển thị issue từ Jira và Linear. Bạn đọc, bình luận, đổi trạng thái và người phụ trách, sửa và tạo issue ngay tại đây. Zode kết nối thẳng từ máy của bạn tới Jira hoặc Linear bằng tài khoản của chính bạn; không có gì đi qua máy chủ của zodekit.

## Mở tab

Chạy lệnh `issue trackers: open issues` trong bảng lệnh. Tab mở ở giữa cửa sổ như một tệp. Khi đã kết nối ít nhất một dịch vụ, thanh nút cạnh danh sách dự án cũng có nút mở tab này.

Zode không mở lại tab này khi khởi động, và chưa gửi gì tới Jira hay Linear cho đến khi bạn mở tab. Tab cũng không tự làm mới: bấm **Refresh** (ở danh sách) hoặc **Reload** (ở một issue) để đọc lại.

## Kết nối

Lần đầu mở, tab hiện một biểu mẫu. Chọn loại dịch vụ, đặt tên cho kết nối rồi điền:

| Loại                          | Cần có                                                            |
| ----------------------------- | ----------------------------------------------------------------- |
| **Jira Cloud**                | Địa chỉ site, ví dụ `acme.atlassian.net`, email và API token.     |
| **Jira Server / Data Center** | Địa chỉ Jira và personal access token tạo trong hồ sơ của bạn.    |
| **Linear**                    | Personal API key, tạo trong mục **Security & access** của Linear. |

Với Jira Cloud, hãy tạo token **không có scope**: token giới hạn scope không dùng được ở đây.

Khi bấm **Connect**, Zode thử đọc tài khoản bằng thông tin vừa nhập và cho biết đó là tài khoản của ai. Nếu không đọc được thì không có gì được lưu. Bạn có thể giữ nhiều kết nối và chuyển qua lại bằng menu ở trên cùng; **Add Connection** để thêm kết nối mới.

Địa chỉ phải dùng `https`. Chỉ máy chủ chạy ngay trên máy này (`localhost`) mới được dùng `http`.

## Token được lưu ở đâu

Token hoặc key nằm trong keychain của hệ điều hành, gắn với đúng địa chỉ bạn đã nhập khi lưu. Zode chỉ gửi nó tới địa chỉ đó: máy chủ chuyển hướng sang nơi khác thì Zode từ chối. Token không bị ghi vào settings hay log.

Riêng bản phát triển (development) của Zode lưu token dạng văn bản thuần trong tệp `development_credentials` ở thư mục cấu hình, và biểu mẫu có ghi rõ điều này.

Tên, địa chỉ, email và tên tài khoản của các kết nối (không kèm token) được lưu trong cơ sở dữ liệu cục bộ của Zode.

**Disconnect** xoá token đã lưu cùng kết nối. Thao tác này không thu hồi token; muốn chặn hẳn thì thu hồi nó trong Jira hoặc Linear.

## Tìm issue

- **Danh sách**: Assigned to Me (giao cho bạn), Reported by Me (bạn tạo) và Recently Updated (cập nhật trong 30 ngày gần nhất).
- **Lọc**: chọn một project của Jira hoặc một team của Linear.
- **Tìm kiếm**: gõ từ khoá rồi nhấn Enter.
- **JQL** (chỉ Jira): bật **JQL** để gửi nguyên văn câu truy vấn bạn gõ. Bộ lọc project không áp dụng cho câu này.
- **Load More** tải trang tiếp theo.

Mỗi dòng gồm mã issue, tiêu đề, trạng thái, độ ưu tiên, người phụ trách và thời điểm thay đổi gần nhất. Bấm vào một dòng để mở issue đó trong tab riêng.

## Đọc một issue

Tab của issue hiển thị mô tả, bình luận, trạng thái, người phụ trách, độ ưu tiên, nhãn, issue cha và issue con, cùng nút **Open in Browser**.

Với Jira Server và Data Center, issue cha và con chỉ gồm sub-task: Zode không hiện quan hệ giữa epic và các issue của nó.

Định dạng của Jira được chuyển sang Markdown. Phần nào Markdown không biểu diễn được thì hiện dưới dạng chữ hoặc được ghi là nội dung không hỗ trợ; tệp đính kèm chỉ hiện tên. Zode không tải ảnh, chỉ mở liên kết `http` và `https`, và hỏi lại trước khi mở một liên kết mà chữ hiển thị ghi một trang khác với nơi nó dẫn tới.

## Làm việc trên một issue

**New Worktree** trong tab của issue mở form tạo [worktree](./git.md) cho repository đang dùng, với tên nhánh lấy từ mã và tiêu đề của issue. Chọn một agent ở đó thì nội dung issue được đặt sẵn vào ô nhập của agent để bạn đọc lại rồi gửi. Issue cũng hiện trên thẻ của worktree.

Pull request mở từ worktree đó nhắc tới issue bằng mã, ví dụ `Refs ABC-12`; merge pull request không tự đổi trạng thái của issue.

## Sửa issue

Mọi thay đổi đều do bạn bấm nút.

- **Comment**: bình luận bằng Markdown. Với Jira Server và Data Center, bình luận và mô tả viết bằng cú pháp đánh dấu riêng của Jira và được gửi nguyên văn.
- **Trạng thái**: menu chỉ đưa ra những bước chuyển mà dịch vụ cho phép từ trạng thái hiện tại. Bước nào đòi điền thêm trường thì Zode mở issue trong trình duyệt.
- **Người phụ trách**: giao cho chính bạn, tìm người khác để giao, hoặc bỏ giao.
- **Tiêu đề và mô tả**: sửa rồi bấm **Save**. Nếu người khác đã đổi nội dung từ lúc bạn bắt đầu sửa thì Zode không lưu. Mô tả Jira có định dạng mà Zode không giữ nguyên được thì không sửa được tại đây; hãy sửa trên trình duyệt.
- **New Issue**: chọn project hoặc team (với Jira chọn thêm loại issue), rồi nhập tiêu đề và mô tả. Project bắt buộc thêm trường khác sẽ từ chối; khi đó hãy tạo issue trong Jira.

Khi không nhận được phản hồi cho một thay đổi, chẳng hạn do rớt mạng, Zode báo là thay đổi **may have been applied** (có thể đã được áp dụng) và không tự gửi lại. Hãy kiểm tra issue trước khi thử lại. Nội dung bạn đã gõ vẫn còn nguyên.

Khi dịch vụ giới hạn tần suất gọi, thông báo cho biết lúc nào thử lại được.
