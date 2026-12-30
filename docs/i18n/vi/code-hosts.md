---
title: GitLab, Bitbucket, Azure DevOps và Gitea
description: Đọc, review, merge và mở merge request, pull request của GitLab, Bitbucket Cloud, Azure DevOps, Gitea và Forgejo trong tab Reviews.
---

# GitLab, Bitbucket, Azure DevOps và Gitea

Tab Reviews hiển thị merge request và pull request của GitLab, Bitbucket Cloud, Azure DevOps và Gitea (cả Forgejo). Bạn đọc chúng cùng diff và kết quả kiểm tra, bình luận, duyệt, merge, đóng và mở cái mới ngay tại đây. Zode kết nối thẳng từ máy của bạn tới dịch vụ bằng tài khoản của chính bạn; không có gì đi qua máy chủ của zodekit. GitHub có [tab riêng](./github.md).

## Mở tab

Chạy lệnh `code hosts: open reviews` trong bảng lệnh. Tab mở ở giữa cửa sổ như một tệp. Khi đã kết nối ít nhất một dịch vụ, thanh nút cạnh danh sách dự án cũng có nút mở tab này.

Zode không mở lại tab này khi khởi động, và chưa gửi gì tới dịch vụ cho đến khi bạn mở tab. Tab cũng không tự làm mới: bấm **Refresh** (ở danh sách) hoặc **Reload** (ở một review) để đọc lại.

## Kết nối

Lần đầu mở, tab hiện một biểu mẫu. Chọn loại dịch vụ, đặt tên cho kết nối rồi điền:

| Loại                | Địa chỉ                                                          | Token                  | Quyền token cần có                                                       |
| ------------------- | ---------------------------------------------------------------- | ---------------------- | ------------------------------------------------------------------------ |
| **GitLab**          | Địa chỉ máy chủ của bạn, để trống nếu dùng `gitlab.com`.         | Personal access token. | `api`. Chỉ có `read_api` thì đọc được nhưng không thay đổi được gì.      |
| **Bitbucket**       | Không cần: chỉ hỗ trợ Bitbucket Cloud. Nhập email của tài khoản. | API token có scope.    | `read:user`, `read:repository`, `read:pullrequest`, `write:pullrequest`. |
| **Azure DevOps**    | Địa chỉ tổ chức, ví dụ `dev.azure.com/acme`.                     | Personal access token. | **Code (Read & write)**.                                                 |
| **Gitea / Forgejo** | Địa chỉ máy chủ, ví dụ `codeberg.org`.                           | Access token.          | `read:user`, `write:repository`, `write:issue`.                          |

Khi bấm **Connect**, Zode thử đọc tài khoản bằng thông tin vừa nhập và cho biết đó là tài khoản của ai. Nếu không đọc được thì không có gì được lưu. Bạn có thể giữ nhiều kết nối và chuyển qua lại bằng menu ở trên cùng; **Add Connection** để thêm kết nối mới.

Địa chỉ phải dùng `https`. Chỉ máy chủ chạy ngay trên máy này (`localhost`) mới được dùng `http`.

## Token được lưu ở đâu

Token nằm trong keychain của hệ điều hành, gắn với đúng địa chỉ bạn đã nhập khi lưu. Zode chỉ gửi nó tới địa chỉ đó: máy chủ chuyển hướng sang nơi khác thì Zode từ chối. Token không bị ghi vào settings hay log.

Riêng bản phát triển (development) của Zode lưu token dạng văn bản thuần trong tệp `development_credentials` ở thư mục cấu hình, và biểu mẫu có ghi rõ điều này.

**Disconnect** xoá token đã lưu cùng kết nối. Thao tác này không thu hồi token; muốn chặn hẳn thì thu hồi nó trên dịch vụ.

## Chọn dự án

Tab đọc các remote của những repository trong workspace và đưa ra các dự án nằm trên kết nối đang chọn. Remote qua SSH được khớp theo tên máy chủ. Với một fork, dự án của remote `upstream` đứng trước.

Khi có remote trỏ tới một dịch vụ bạn chưa kết nối, tab gợi ý nút **Connect** kèm sẵn địa chỉ. Gợi ý này chỉ có với dịch vụ nhận ra được qua tên, như `gitlab.com`, `bitbucket.org`, `codeberg.org` hoặc máy chủ có chữ `gitlab`, `gitea` trong tên. Địa chỉ không thuộc các dịch vụ công khai sẽ kèm cảnh báo: nó do người tạo repository viết, và token của bạn sẽ được gửi tới đó.

Bạn cũng có thể gõ một dự án khác rồi nhấn Enter: `group/project` với GitLab, `workspace/repository` với Bitbucket, `project/repository` với Azure DevOps và `owner/repository` với Gitea.

## Đọc và xử lý một review

Danh sách hiện các review đang mở, đã merge hoặc đã đóng: của mọi người, của bạn, hoặc đang chờ bạn review. **Load More** tải trang tiếp theo.

Tab của một review gồm mô tả và bình luận, trạng thái, nhánh, người review và lượt duyệt, kết quả kiểm tra hoặc pipeline kèm liên kết, và các tệp thay đổi cùng diff. Trên Gitea và Forgejo, Zode đọc tối đa 300 review, và bình luận theo dòng của 30 review trong số đó; khi còn nhiều hơn, tab cho biết có thể thiếu bình luận, người review hoặc lượt duyệt. Trên Bitbucket, Gitea và Forgejo, danh sách kiểm tra cho biết khi còn nhiều mục kiểm tra hơn số đang hiện.

- **Approve** và **Merge** áp dụng cho đúng commit bạn đang xem. Nếu có commit mới đến sau đó thì không có gì được gửi: bấm **Reload**, đọc phần mới rồi làm lại.
- **Merge** chỉ đưa ra những cách dự án cho phép và hỏi lại trước khi merge. **Close** cũng hỏi lại.
- **Comment** viết bằng Markdown.

Nếu mất phản hồi của một thay đổi, chẳng hạn do rớt mạng, Zode báo thay đổi đó **có thể đã được áp dụng** (may have been applied) và không tự gửi lại. Hãy kiểm tra review trước khi thử lại.

## Mở cái mới

**New Merge Request** hoặc **New Pull Request** mở biểu mẫu cho nhánh đang checkout. Nếu nhánh còn commit chưa push thì Zode push trước, và hỏi mật khẩu khi git cần. Zode không bao giờ push nhánh mặc định của repository theo đường này. Nếu hai nhánh đó đã có sẵn một review đang mở thì Zode mở nó ra.

## Mỗi dịch vụ hỗ trợ những gì

|                             | GitLab                              | Bitbucket Cloud                    | Azure DevOps                                          | Gitea / Forgejo                                                     |
| --------------------------- | ----------------------------------- | ---------------------------------- | ----------------------------------------------------- | ------------------------------------------------------------------- |
| Xem danh sách, đọc, comment | Có                                  | Có                                 | Có                                                    | Có                                                                  |
| Người review và lượt duyệt  | Có                                  | Có                                 | Có, dưới dạng phiếu (vote)                            | Có                                                                  |
| Kết quả kiểm tra            | Pipeline và commit status           | Build status                       | Status và branch policy                               | Commit status                                                       |
| Diff của tệp                | GitLab gửi sẵn, trừ tệp quá lớn     | Bitbucket gửi sẵn                  | Zode tự tạo từ hai phiên bản khi bạn mở tệp           | Máy chủ gửi sẵn                                                     |
| Comment trên từng dòng      | Có                                  | Trên trình duyệt                   | Trên trình duyệt                                      | Có                                                                  |
| Duyệt và rút lại lượt duyệt | Có                                  | Có                                 | Có                                                    | Có                                                                  |
| Cách merge                  | Theo cài đặt của dự án, hoặc squash | Merge commit, squash, fast-forward | Merge commit, squash, rebase, rebase kèm merge commit | Merge commit, rebase, rebase kèm merge commit, squash, fast-forward |
| Mở mới từ một fork          | Có                                  | Có                                 | Trên trình duyệt                                      | Có                                                                  |

GitLab cũ hơn 15.7 không liệt kê được các tệp thay đổi.
