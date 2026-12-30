---
title: Trình duyệt
description: Mở trang web trong một tab ngay cạnh code, chỉ cho agent chỗ cần sửa trên trang, và giữ hồ sơ, mật khẩu, tiện ích mở rộng.
---

# Trình duyệt

Zode có một trình duyệt mở thành tab trong editor. Biểu tượng quả địa cầu trên rail bên trái, ngay trên biểu tượng database, mở nó (`browser: toggle browser` trong command palette). Bấm lần nữa để quay về tab đang đọc.

Trình duyệt dùng nhân web có sẵn của hệ điều hành: WebKit trên macOS, Microsoft Edge WebView2 trên Windows, và Chrome, Chromium, Edge, Brave hoặc Vivaldi đã cài trên Linux. Không tải thêm gì, và không có gì chạy cho tới khi một tab trình duyệt được hiện ra.

## Nền tảng

| Nền tảng | Nhân                       | Công cụ cho dev          | Hồ sơ            | Extension Chrome |
| -------- | -------------------------- | ------------------------ | ---------------- | ---------------- |
| macOS    | WebKit (như Safari)        | Web Inspector của Safari | macOS 14 trở lên | —                |
| Windows  | WebView2 (Chromium)        | Edge DevTools            | Có               | Có               |
| Linux    | Chromium đã cài, chạy ngầm | —                        | Có               | Có               |

Trên máy Windows chưa cài WebView2 runtime, và trên Linux không có trình duyệt nào kể trên, link mở bằng trình duyệt mặc định, còn tab trình duyệt có nút **Open in Default Browser**.

Không dùng được Lighthouse. Khi cần, bấm **Open in Default Browser** trên thanh công cụ.

### Trên Linux

Zode chạy trình duyệt nó tìm thấy mà không mở cửa sổ riêng, dữ liệu để tách khỏi dữ liệu trình duyệt của bạn, rồi vẽ trang ngay trong tab. Muốn chọn trình duyệt nào thì đặt đường dẫn tới chương trình đó:

```json
{
  "browser": {
    "chromium_path": "/usr/bin/brave-browser"
  }
}
```

So với các hệ điều hành khác:

- Không có công cụ cho dev và không có menu chuột phải. Các bảng console, mạng và lưu trữ vẫn dùng được.
- Nút **Copy** của chính trang web không chép được vào clipboard của bạn. Bấm `ctrl-c` thì được.
- **Print** lưu trang thành file PDF vào thư mục Downloads.
- Mỗi lần bạn bấm, trang được mười lượt tải xuống. Trang tự đóng khi còn đang lưu file thì tab của nó vẫn giữ cho tới khi lưu xong.
- Trang không dùng được camera, micro hay vị trí, và trang đòi tên và mật khẩu bằng hộp thoại của trình duyệt thì không mở được.
- Chromium từ Snap Store không đọc được thư mục ẩn trong thư mục home. Extension có thể không nạp được, và có thể không tải lên được file từ các thư mục đó. Trình duyệt khác không bị giới hạn này.

## Mở link

Link trong terminal, trong code, trong popup hover, trong Markdown preview và trong câu trả lời của agent mở trong trình duyệt của Zode khi bạn giữ `cmd` (macOS) hoặc `ctrl` (Linux, Windows) rồi bấm. Chuột phải vào link để chọn:

- **Open in IDE Browser**: mở trong trình duyệt của Zode
- **Open in Default Browser**: mở bằng trình duyệt mặc định
- **Copy Link**: chép link

Chỉ link `http` và `https` mở trong Zode. Đăng nhập Zode, GitHub và các dịch vụ khác luôn dùng trình duyệt mặc định, vì các trang đó cần phiên đăng nhập đã lưu ở đó.

Muốn link mở bằng trình duyệt mặc định thì đặt:

```json
{
  "browser": {
    "open_links_in": "system"
  }
}
```

### Link từ project remote

Trong project mở qua SSH, link tới `localhost` trỏ vào máy remote. Khi bạn mở link đó, Zode forward cổng qua kết nối SSH của project rồi mở địa chỉ đã forward, ví dụ `http://localhost:3000` thành `http://127.0.0.1:3000` trên máy bạn. Cổng này hiện trong danh sách sau nút **Ports**, bạn tắt được ở đó, và giữ tới khi project ngắt kết nối. Nếu không forward được cổng, Zode báo lỗi kèm nút **Open original URL** và không tự mở gì. Kết nối Docker và các kết nối không phải SSH thì mở link đúng như viết.

Muốn mở link `localhost` đúng như viết, không forward, thì tắt đi:

```json
{
  "browser": {
    "forward_remote_localhost": false
  }
}
```

## Design Mode

Muốn sửa chỗ nào trên trang thì chỉ thẳng vào đó, khỏi phải tả. Bật **Design Mode** trên thanh công cụ (`browser: toggle design mode`), bấm vào một phần tử rồi ghi cần đổi gì. Chọn bao nhiêu phần tử cũng được, xong bấm **Send to Agent**: các ghi chú được đặt vào ô nhập của một tab agent để bạn đọc lại rồi tự gửi. Nếu agent còn đang khởi động hoặc đang hỏi bạn điều gì, ghi chú vẫn nằm nguyên và Zode cho biết lý do; chờ agent về dấu nhắc rồi gửi lại.

Muốn khoanh hay chỉ cho rõ thì bấm biểu tượng cây bút trên ghi chú rồi vẽ lên ảnh: nét tay, hình chữ nhật và mũi tên, đều màu đỏ. **Undo** (`cmd-z`, `ctrl-z`) bỏ nét vừa vẽ, **Done** giữ hình vẽ, **Cancel** bỏ những gì bạn vừa làm. Agent nhận ảnh có kèm hình bạn vẽ. Việc vẽ cần cửa sổ soạn thảo, nên trình duyệt ở cửa sổ riêng không có nút này.

Mỗi ghi chú kèm HTML của phần tử, các style chính, vị trí trên trang và ảnh chụp nó. Những gì gõ trong ô mật khẩu bị bỏ ra, các phần của địa chỉ trang có thể chứa bí mật cũng vậy. Chữ lấy từ trang được đánh dấu là của trang, không phải của bạn, vì nó có thể tìm cách điều khiển agent. **Copy Notes** chép đúng nội dung đó để dùng chỗ khác, và đó cũng là cách gửi ghi chú từ trình duyệt ở cửa sổ riêng. Ảnh của những ghi chú đã gửi hoặc đã chép nằm trong thư mục tạm của Zode khoảng một tuần để agent xem; ảnh còn lại bị xoá cùng ghi chú.

## Công cụ trình duyệt cho agent

Tab agent mở trong project local hoặc WSL được Zode cấp các công cụ trình duyệt qua MCP. Nhờ vậy agent mở và thao tác trang ngay trong tab trình duyệt của Zode, không cần mở một trình duyệt riêng. Trang đầu tiên mở ở một khung bên cạnh agent; các trang sau dùng lại tab đó, trừ khi agent xin tab mới.

| Công cụ                    | Việc nó làm                                                                                                         |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `browser_open`             | Mở địa chỉ http hoặc https (hoặc tên máy như `localhost:3000`) và chờ trang tải xong                                |
| `browser_snapshot`         | Liệt kê tiêu đề, chữ, link, nút và ô nhập trên trang, mỗi phần tử điều khiển có một mã như `e12`                    |
| `browser_screenshot`       | Chụp ảnh phần trang đang hiện, cả trang, hoặc một phần tử                                                           |
| `browser_click`            | Bấm vào phần tử theo mã                                                                                             |
| `browser_type`             | Gõ vào ô nhập theo mã, hoặc chọn một mục của danh sách chọn; có thể nhấn Enter sau đó                               |
| `browser_press_key`        | Gửi một phím như `Escape` tới phần tử đang được chọn                                                                |
| `browser_eval`             | Chạy JavaScript trong trang và trả về kết quả; dùng được `await`                                                    |
| `browser_wait_for`         | Chờ tối đa 30 giây cho tới khi một đoạn chữ xuất hiện                                                               |
| `browser_console_messages` | Liệt kê những gì trang đã ghi ra console từ lần tải gần nhất                                                        |
| `browser_network_requests` | Liệt kê các request của trang: phương thức, mã trạng thái, loại, thời gian và địa chỉ, không có header hay nội dung |
| `browser_tabs`             | Liệt kê các tab agent đã mở và tab nào đang được dùng                                                               |
| `browser_switch_tab`       | Chuyển sang dùng một tab khác trong số đó                                                                           |
| `browser_set_viewport`     | Hiển thị trang theo [cỡ thiết bị](#device-sizes)                                                                    |
| `browser_close`            | Đóng tab hiện tại của agent, trừ khi tab còn ghi chú thiết kế bạn chưa gửi                                          |

Hai danh sách giữ lại những dòng mới nhất, tối đa 200 dòng, và báo khi đã bị cắt. Nếu tắt cài đặt `browser.devtools_capture`, Zode không ghi lại console lẫn request, và hai công cụ này sẽ báo như vậy. Địa chỉ trong hai danh sách được che phần bí mật, giống như [lịch sử](#the-toolbar).

Các công cụ chỉ chạm được vào những tab agent tự mở bằng `browser_open`, không bao giờ đụng tới tab của bạn. Chúng dùng hồ sơ mà tab mới trong project đang dùng, cùng cookie của hồ sơ đó, nên trang nào bạn đã đăng nhập trong Zode thì agent cũng đang ở trạng thái đăng nhập: agent chạy ở chế độ không hỏi quyền có thể thao tác trên trang đó với tư cách của bạn. Chữ agent đọc được là của trang web, không phải của bạn, và có thể tìm cách điều khiển agent. Khi đưa chữ lấy từ trang cho agent, Zode đánh dấu đó là nội dung của trang.

Claude Code, Codex, Copilot và opencode có các công cụ này. Antigravity thì không, vì nó không nhận được MCP server cho riêng một phiên. Agent sẽ hỏi trước lần đầu dùng mỗi công cụ, như với mọi công cụ MCP khác, trừ khi chạy ở chế độ không hỏi quyền. Trong Claude Code, gõ `/mcp` để kiểm tra; server có tên `zode`.

Với project WSL, agent dùng các công cụ bằng cách chạy file Zode của Windows từ bên trong WSL, nên WSL phải bật tính năng chạy chương trình Windows (interop, mặc định đã bật). Project qua SSH hay trong container không có các công cụ này, vì agent ở đó không có đường nào tới máy của bạn.

Muốn tắt các công cụ cho những agent mở sau đó:

```json
{
  "browser": {
    "agent_browser_tools": false
  }
}
```

## Thanh công cụ

Lùi, tiến, tải lại (thành nút dừng khi đang tải), ô địa chỉ, cỡ xem trước, công cụ cho dev và **Open in Default Browser**. Gõ vào ô địa chỉ thứ không phải địa chỉ thì Zode tìm kiếm, theo địa chỉ trong `browser.search_url` (`%s` là chỗ chèn chữ vừa gõ); để trống hoặc ghi địa chỉ tương đối thì dùng DuckDuckGo. `localhost` và địa chỉ IP mở bằng `http`, địa chỉ khác bằng `https`.

Khi bạn gõ, ô địa chỉ gợi ý tối đa tám trang mà [hồ sơ](#profiles) của tab đã ghé, khớp theo tiêu đề và địa chỉ, trang ghé nhiều và gần đây nhất đứng trước. Bấm `up` hoặc `down` để chọn rồi `enter` để tới đó, hoặc bấm chuột vào dòng gợi ý. `escape` đóng danh sách. Chưa chọn dòng nào thì `enter` đi theo đúng chữ bạn gõ.

Một trang được tính là đã ghé khi tab dừng ở đó một giây. Sau đó nếu trang đổi địa chỉ mà không tải lại thì chỉ có thêm một mục, theo địa chỉ mới nhất. Mỗi hồ sơ giữ 2.000 trang gần nhất trong một file trên máy bạn, trong đó mỗi trang web tối đa 200. Trang trong tab do agent mở thì không được lưu. **Clear browsing data** xoá lịch sử này. Địa chỉ được lưu không kèm phần bí mật. Tên người dùng và mật khẩu đứng trước tên máy chủ bị bỏ. Giá trị của những tham số chỉ dùng để chứa bí mật, như token, password, secret hay chữ ký, được thay bằng `***`. Giá trị của `code`, `key`, `state`, `nonce`, `auth`, `session`, `sessionid` và `sid` chỉ bị thay khi dài từ 16 ký tự trở lên. Phần sau dấu `#` cũng vậy, kể cả hash route. Tiêu đề trang mà bản thân nó là một địa chỉ, như trang không có tiêu đề riêng có thể được gán, cũng được che như vậy. Gợi ý nào từng có giá trị như thế thì mở ra với `***` ở chỗ đó. Địa chỉ do bản Zode cũ hơn lưu cũng được che như vậy khi lịch sử được đọc, và được lưu ở dạng đã che vào lần thay đổi kế tiếp.

| Việc                | macOS                                | Linux, Windows               |
| ------------------- | ------------------------------------ | ---------------------------- |
| Vào ô địa chỉ       | `cmd-l`                              | `ctrl-l`                     |
| Tải lại             | `cmd-r`                              | `ctrl-r`, `f5`               |
| Lùi / tiến          | `cmd-[` / `cmd-]`                    | `alt-left` / `alt-right`     |
| Công cụ cho dev     | `cmd-alt-i`                          | `ctrl-shift-i`, `f12`        |
| Tìm trong trang     | `cmd-f`, rồi `enter` / `shift-enter` | `ctrl-f`, `f3` / `shift-f3`  |
| Phóng to, thu nhỏ   | `cmd-=`, `cmd--`, `cmd-0`            | `ctrl-=`, `ctrl--`, `ctrl-0` |
| Tab trình duyệt mới | `cmd-t`                              | `ctrl-t`                     |

In và xoá dữ liệu duyệt nằm trong command palette (`browser: print`, `browser: clear browsing data`).

**Open in a Floating Window** trên thanh công cụ mở trang trong một cửa sổ riêng luôn nằm trên các cửa sổ khác, có trang riêng; tab cũ vẫn giữ nguyên. Link đòi mở cửa sổ mới thì mở ngay trong trang của cửa sổ đó. Browser cũng có trong menu `+` của floating dock.

Công cụ cho dev luôn mở thành cửa sổ riêng, kể cả khi mở bằng **Inspect Element** trong menu chuột phải của trang. Nút ghim cạnh nút công cụ cho dev giữ cửa sổ công cụ luôn nằm trên cửa sổ Zode, bấm qua lại trên trang mà nó vẫn hiện. Nút áp cho mọi tab trình duyệt và giữ đến khi tắt Zode. Công cụ mở từ cửa sổ nổi luôn nằm trên cửa sổ đó, ghim hay không.

Trang chỉ xin mở cửa sổ mới được với địa chỉ web (`http`, `https` hoặc trang trống); yêu cầu mở `file:`, `javascript:` và địa chỉ khác bị bỏ qua. Ô địa chỉ và địa chỉ lưu của tab luôn lấy từ chính trình duyệt, không bao giờ từ trang.

## Cỡ thiết bị

Menu cỡ trên thanh công cụ hiện trang theo cỡ điện thoại, máy tính bảng hoặc laptop, đặt giữa tab. Cỡ điện thoại và iPad còn gửi user agent di động, để trang nào dựa vào đó sẽ trả bản mobile; chuyển sang hoặc ra khỏi các cỡ này thì trang tải lại. Nút xoay đổi chiều thiết bị.

## Hồ sơ

Mỗi hồ sơ giữ cookie, dữ liệu trang, lịch sử, mật khẩu và extension riêng, nên tab này đăng nhập tài khoản công việc còn tab kia đăng nhập tài khoản cá nhân được. Nút hồ sơ trên thanh công cụ chuyển tab sang hồ sơ khác, trang sẽ tải lại, và chọn hồ sơ mà tab mới trong project này dùng.

**Manage Profiles…** trong cùng menu đó (`browser: manage browser`) mở một cửa sổ để thêm, đổi tên, xoá hồ sơ và chọn hồ sơ mà tab mới dùng ở những nơi khác. Xoá một hồ sơ là xoá mọi thứ nó đã giữ. Không xoá được hồ sơ **Default**.

### Mang theo đăng nhập sẵn có

**Import Cookies** trong cửa sổ đó chép cookie vào một hồ sơ, để những trang bạn đã đăng nhập ở nơi khác cũng đăng nhập sẵn ở đây. Cookie lấy từ:

- **Một trình duyệt trên máy này:** Chrome, Edge, Brave, Vivaldi, Chromium hoặc Firefox. Hệ thống có thể hỏi bạn có cho Zode đọc khoá của trình duyệt không.
- **Một file** theo định dạng `cookies.txt`, hoặc JSON do các extension cookie xuất ra.

Chỉ nêu tên những trang bạn cần chứ đừng lấy hết: cookie còn hạn bao lâu thì có giá trị như mật khẩu bấy lâu, và agent cũng dùng hồ sơ đó.

Chrome và Edge bản mới trên Windows khoá cookie cho riêng trình duyệt. Zode không tìm cách lách; nó cho biết có bao nhiêu cookie không đọc được, và muốn mang các cookie đó sang thì dùng file. Cookie của Safari không được đọc.

### Mật khẩu

Zode có thể đề nghị lưu mật khẩu bạn dùng để đăng nhập, rồi điền lại từ nút trên ô địa chỉ. Tính năng này tắt cho tới khi bạn bật:

```json
{
  "browser": {
    "password_manager": true
  }
}
```

Mật khẩu được mã hoá trên máy này, mỗi hồ sơ một phần riêng, khoá nằm trong keychain của hệ thống. Mật khẩu chỉ được điền khi bạn chọn, và chỉ trên trang nó được lưu cho. Agent không có công cụ nào đọc mật khẩu đã lưu, nhưng agent đọc được những gì có trên trang nó mở, kể cả ô đã điền sẵn. Mật khẩu đã chép sẽ bị xoá khỏi clipboard sau một phút, hoặc khi bạn thoát Zode, trừ khi bạn đã chép thứ khác sau đó. Trên Windows, nó còn không được đưa vào lịch sử clipboard và không bị gửi sang các thiết bị khác của bạn.

**Passwords** trong cửa sổ quản lý liệt kê các mật khẩu, chép một cái, thêm bằng tay, và nhập file CSV mà trình duyệt và trình quản lý mật khẩu xuất ra. Nhập xong hãy xoá file đó: nó không được mã hoá.

### Extension

Trên Windows và Linux, hồ sơ có thể dùng extension Chrome, như React DevTools. Trong **Extensions**, dán link của extension trên Chrome Web Store, hoặc chọn thư mục của extension bạn đang viết. Trước khi bạn thêm, Zode liệt kê mọi trang nó đọc được, những gì khác nó làm được và những quyền nó có thể xin sau này. Nếu thêm vào sẽ thay một extension đã cài trong hồ sơ, Zode nêu tên và phiên bản của extension đó, và bản mới tiếp nhận những gì bản cũ đã lưu.

Nút extension trên thanh công cụ liệt kê các extension đang dùng và mở trang hoặc phần tuỳ chọn của chúng. Extension không tự cập nhật; muốn có bản mới nhất thì thêm lại. Những phần của Chrome mà Zode không có, như popup trên thanh công cụ của extension, được mở thành một trang, và extension phụ thuộc vào chúng có thể không chạy.

## File PDF, âm thanh và video

Mở một trong các loại file dưới đây từ bảng dự án hoặc trình tìm file thì file hiện trong một tab trình duyệt, thay cho mớ chữ không đọc được như trước:

- **PDF** — `.pdf`
- **Âm thanh** — `.mp3`, `.wav`, `.m4a`, `.aac`, `.ogg`, `.oga`, `.flac`, `.opus`
- **Video** — `.mp4`, `.m4v`, `.mov`, `.webm`

Tab mang tên file, và mở lại file đó sẽ quay về tab cũ. File được hiển thị bằng chính engine dùng cho trang web, nên engine phát được định dạng nào thì Zode phát được định dạng đó.

Vài điều nên biết:

- Âm thanh và video phát ngay khi tab được hiện.
- Tab đang phát âm thanh hoặc video không bị [giải phóng khi ẩn](#memory), để khỏi bị ngắt.
- File mà engine không hiển thị được vẫn nằm trong tab của nó kèm một thông báo. File không bị lưu vào thư mục tải xuống.
- Tab của file chỉ hiện đúng file đó: bấm link hay thả một file khác vào không đưa tab sang file khác trên máy bạn.
- Với dự án ở xa, file được chép về máy bạn trước nên mở chậm hơn một chút. File trên 100 MiB bị từ chối, và file thứ tư cũng bị từ chối khi ba file khác còn đang chép. Giới hạn này cũng chặn file đã lớn lên sau khi dự án liệt kê nó. Bản chép bị xoá khi đóng tab, và tab như vậy không tự mở lại sau khi khởi động lại.
- Mất kết nối tới máy ở xa thì bản chép đang dở dừng lại và tab cho biết lý do. Kết nối lại rồi mở file lần nữa.
- Khách trong một dự án chia sẻ vẫn nhận file như trước, không phải trong tab trình duyệt.
- Đổi tên hoặc chuyển file thì tab vẫn trỏ tới đường dẫn cũ.

## Cookie, tải xuống và quyền

Cookie và dữ liệu trang dùng chung cho mọi tab trình duyệt cùng một [hồ sơ](#profiles), trong mọi project, và còn giữ khi bạn thoát app. **Clear browsing data** xoá cookie và dữ liệu của hồ sơ mà tab đang dùng, cùng lịch sử của hồ sơ đó.

File tải xuống vào thư mục Downloads (tạo nếu chưa có), không bao giờ ghi đè file có sẵn. Tên mà hệ thống file từ chối, như `CON`, dấu chấm ở cuối hay `?`, được đổi đi. Thanh dưới trang hiện tiến độ và nút **Show in Folder**.

Trên macOS và Windows, khi trang xin dùng camera hay micro, hệ điều hành hỏi bạn trước. Trên Linux yêu cầu như vậy bị từ chối.

## Bộ nhớ

Tab trình duyệt không tốn gì cho tới khi được hiện ra. Tab bạn không xem trong 10 phút sẽ giải phóng trang, quay lại thì tải lại; tab đang tải xuống giữ trang cho tới khi tải xong. Đổi thời gian, hoặc tắt bằng `0`:

```json
{
  "browser": {
    "unload_hidden_tabs_after_minutes": 10
  }
}
```

Mở lại project thì tab trình duyệt được khôi phục, chỉ giữ địa chỉ; mỗi trang tải khi bạn hiện tab đó lần đầu.
