# Link chia sẻ

Link chia sẻ giúp bạn đưa kết quả truy vấn cơ sở dữ liệu cho người không dùng
Zode. Kết quả được mã hoá **ngay trên máy bạn** rồi mới tải lên; người nhận
mở link bằng trình duyệt. Họ không cần tài khoản, trừ khi bạn chọn riêng
ai được mở. Muốn tạo link thì bạn phải đăng nhập
[tài khoản Zode](./account.md).

## Tạo link

Chạy truy vấn, rồi bấm nút hình mắt xích phía trên bảng kết quả (**Share Result as
Link**), hoặc chạy `database: share result as link` từ bảng lệnh. Bạn cũng có thể
bấm chuột phải vào các dòng đã chọn rồi chọn **Share Row as Link…** hoặc
**Share Rows as Link…** để chia sẻ đúng các dòng đã chọn.

Link chứa đúng những gì bảng đang hiện: trang hiện tại, hoặc chỉ các dòng
bạn đã chọn. Thay đổi chưa lưu không được gửi kèm. Cửa sổ mở ra cho biết
có bao nhiêu dòng, phần tải lên nặng bao nhiêu và gói của bạn còn tạo được
mấy link, rồi hỏi năm điều:

- **Name (optional)** — tên link, không bắt buộc, tối đa 100 ký tự, để sau này dễ phân biệt.
  Chỉ bạn thấy tên, trong **Link của tôi**. Khác với kết quả, tên không được mã hoá.
- **Who can open it** — ai xem được: bất cứ ai có link, hoặc chỉ những người và nhóm
  bạn chọn; xem [bên dưới](#who-can-read-it).
- **Include the SQL statement** — kèm câu lệnh SQL; mặc định không đánh dấu.
- **Link expires after** — hết hạn sau 1, 7, 30 hay 90 ngày, hoặc **Longest**,
  tức lâu nhất mà gói cho phép. Mặc định là 30 ngày.
- **Password (optional)** — mật khẩu, không bắt buộc; xem bên dưới.

Bấm **Create Link** thì link được chép vào bộ nhớ tạm và hiện ngay trong cửa sổ,
kèm nút để chép lại và nút để mở. Đóng cửa sổ rồi thì
Zode không hiện lại được link đó nữa.

## Ai đọc được

Khi tạo link, bạn chọn một trong hai:

- **Anyone with the link** (bất cứ ai có link) — ai có nguyên link là đọc được những
  gì bạn chia sẻ. Đây là lựa chọn sẵn, trừ gói Team.
- **Only people and teams I choose** (chỉ người và nhóm tôi chọn) — cần gói Pro trở
  lên. Người nhận phải đăng nhập Zode trước. Với gói Team, đây là lựa chọn sẵn
  và nhóm của bạn đã có trong danh sách.

Thêm người bằng email và thêm nhóm bằng username, ví dụ `@core-sun`, trong cùng một ô.
Có thể dán nhiều mục một lúc. Zode tìm nhóm và hiện tên nhóm trước khi bạn
tạo link. Thêm nhóm cần gói Team, và mỗi link dành cho nhiều nhất
50 người và 10 nhóm.

- Người nhận phải đăng nhập bằng đúng email bạn đã thêm. Ai chưa có tài khoản
  thì tạo miễn phí bằng email đó.
- Mọi người có chỗ trong nhóm đều mở được, kể cả người vào nhóm
  sau này. Ai rời nhóm hoặc không còn chỗ thì không mở được nữa. Nhóm hết gói
  vẫn mở được những link đã có, cho tới khi link hết hạn hoặc bị xoá.
- Bạn luôn mở được link của chính mình.
- Zode không gửi thư cho người bạn thêm. Bạn tự gửi link cho họ.
- Ứng dụng chat có thể mở link bằng trình duyệt riêng của nó, nơi không đăng nhập được.
  Khi đó người nhận nên mở link bằng trình duyệt thường dùng.

Dịch vụ lưu email và nhóm ở dạng đọc được, vì phải dựa vào đó để
kiểm tra. Danh sách này chỉ hiện cho bạn.

Khoá để mở nội dung nằm ngay trong link, sau dấu `#`.
Trình duyệt không gửi phần đó lên máy chủ, nên dịch vụ chỉ lưu nội dung
mà chính nó không đọc được.

Cũng vì vậy mà không ai hiện lại được nguyên link cho bạn: chúng tôi chưa từng có
khoá. Hãy giữ bản đã chép, và chỉ gửi cho người được phép xem dữ liệu đó.
Trước khi chia sẻ, hãy soát xem trong các dòng có mật khẩu, token hay dữ liệu cá nhân không.

Nếu đặt mật khẩu thì người đọc cần cả link lẫn mật khẩu, và vẫn phải
nằm trong số bạn chọn nếu bạn có chọn. Hãy gửi
mật khẩu bằng đường khác, đừng để cạnh link. Bản thân mật khẩu không bao giờ được gửi
lên dịch vụ. Nhập sai năm lần thì link bị khoá 15 phút.

## Người nhận thấy gì

Một trang hiện kết quả dạng bảng, câu lệnh nếu bạn có kèm, ngày
link hết hạn và nút tải các dòng về dạng CSV. Họ cũng có thể báo cáo link
vi phạm.

## Quản lý và xoá link

Mở **Shared Links…** trong menu tài khoản, hoặc chạy `database: manage shared links`.
Danh sách ghi tên, ngày tạo, hạn, dung lượng, số lượt xem và ai mở được từng link;
bạn đổi tên, xoá link hoặc đổi người mở được ngay tại đó. Trang **Link của tôi** trên website có cùng danh sách.
Cả hai nơi đều không hiện lại được link đầy đủ: khoá chỉ nằm trong link bạn đã chép.

Thêm hay gỡ ai thì có hiệu lực từ lần mở link tiếp theo. Gỡ
hết thì chỉ còn mình bạn mở được. Cho bất cứ ai mở thì danh sách bị xoá,
nên Zode sẽ hỏi lại trước. Gói không chọn được người thì bạn vẫn gỡ bớt được,
hoặc mở link cho bất cứ ai.

**Xoá** làm link ngừng ngay và xoá hẳn phần đã lưu cho nó. Đã xoá
thì không lấy lại được. Thứ người khác đã mở hay tải về thì không rút lại được, kể cả
khi bạn gỡ họ khỏi link.

Link hết hạn thì nội dung tự bị xoá. Xoá tài khoản thì link của tài khoản mất theo.

Nếu Zode đóng khi link còn đang được tạo thì link có thể đã tồn tại mà bạn
không có nó trong tay. Lần mở sau Zode sẽ nhắc để bạn xoá.

## Giới hạn

Mỗi link chứa tối đa 10.000 dòng, gói nào cũng vậy. Ô dài quá 64 KiB bị
cắt bớt và có ghi rõ, còn giá trị nhị phân chỉ hiện dung lượng.

|                      | Free    | Pro     | Pro Plus      | Team          |
| -------------------- | ------- | ------- | ------------- | ------------- |
| Số link còn hiệu lực | 5       | 100     | 1.000         | 1.000         |
| Thời hạn dài nhất    | 30 ngày | 90 ngày | không hết hạn | không hết hạn |
| Dung lượng mỗi link  | 1 MiB   | 5 MiB   | 25 MiB        | 25 MiB        |
| Đặt mật khẩu         | không   | không   | có            | có            |
| Cho người được chọn  | không   | có      | có            | có            |
| Cho nhóm             | không   | không   | không         | có            |

Chuyển xuống gói thấp hơn không làm mất link nào ngay. Gói mới giới hạn link tạo
mới, còn link có thời hạn dài hơn mức gói mới cho phép sẽ hết hạn sau 90 ngày.
Chúng tôi gửi email khi đặt ngày hết hạn và nhắc lại trong tuần cuối. Nếu trước
ngày đó bạn quay lại Pro Plus hoặc Team thì link trở về như cũ.
