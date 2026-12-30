---
title: Xem trước CSV và Markdown - Zode
description: Sửa file CSV, TSV dưới dạng bảng và sửa Markdown ngay trên bản xem trước trong Zode.
---

# Xem trước CSV và Markdown

Có hai loại file bạn làm việc được trên bản hiển thị, bên cạnh trình soạn thảo văn bản: CSV và TSV dưới dạng bảng, và Markdown dưới dạng trang đã dựng. Ở cả hai, thứ bạn sửa đi vào cùng một file với trình soạn thảo văn bản, chung lịch sử hoàn tác và chung dấu chưa lưu.

## Bảng CSV và TSV {#csv-tables}

Khi đang mở file `.csv` hoặc `.tsv`, chạy `csv: open preview` để đổi tab của nó thành bảng, hoặc `csv: open preview to the side` để có bảng nằm cạnh phần chữ. File `.tsv` được tách theo dấu tab; với file `.csv`, Zode tự nhận ra nó dùng dấu phẩy, chấm phẩy hay tab.

Nhấn vào một ô để chọn. Sau đó:

| Thao tác                                             | Tác dụng                                                     |
| ---------------------------------------------------- | ------------------------------------------------------------ |
| Nhấn đúp, `Enter`, `F2`                              | Sửa ô                                                        |
| Phím mũi tên                                         | Di chuyển vùng chọn; đi lên từ hàng đầu thì tới hàng tiêu đề |
| `Tab` / `Shift-Tab`                                  | Sang phải hoặc sang trái                                     |
| `Home` / `End`                                       | Cột đầu hoặc cột cuối của hàng                               |
| `Delete`, `Backspace`                                | Xoá trống ô                                                  |
| `Alt-Shift-Up` / `Alt-Shift-Down`                    | Chuyển hàng lên hoặc xuống                                   |
| `Alt-Shift-Left` / `Alt-Shift-Right`                 | Chuyển cột sang trái hoặc sang phải                          |
| `Escape`                                             | Bỏ chọn                                                      |
| `Cmd-C` (macOS), `Ctrl-C`                            | Sao chép chữ trong ô                                         |
| `Cmd-Z` / `Ctrl-Z`                                   | Hoàn tác                                                     |
| `Cmd-Shift-Z` / `Ctrl-Shift-Z`, `Ctrl-Y` (trừ macOS) | Làm lại                                                      |

Trong lúc đang sửa một ô:

| Thao tác            | Tác dụng                                 |
| ------------------- | ---------------------------------------- |
| `Enter`             | Giữ thay đổi và xuống ô dưới             |
| `Tab` / `Shift-Tab` | Giữ thay đổi và sang phải hoặc sang trái |
| `Shift-Enter`       | Xuống dòng ngay trong ô                  |
| `Escape`            | Bỏ thay đổi                              |
| Nhấn ra chỗ khác    | Giữ thay đổi                             |

Nhấn chuột phải vào một ô, một tiêu đề hoặc số thứ tự hàng để chèn hàng phía trên hoặc phía dưới, chuyển hoặc xoá hàng, chuyển cột, chèn cột bên trái hoặc bên phải, hoặc xoá cột. Mỗi lần chuyển là một bước hoàn tác.

Nút ở bên phải tiêu đề cột sắp xếp bảng theo cột đó: bấm một lần là tăng dần, lần nữa là giảm dần, lần thứ ba là bỏ sắp xếp. Số được so theo giá trị số, nên `2` đứng trước `10`, và số đứng trước chữ; ô trống đứng đầu tiên. Chỉ dấu chấm mới đánh dấu phần thập phân: `1,000` và `0,5` không được đọc là số mà sắp xếp như chữ. Sắp xếp chỉ đổi cách hiển thị, không bao giờ đổi file.

Gõ vào ô **Filter rows** phía trên bảng để chỉ hiện những hàng có ô chứa đoạn chữ đó, không phân biệt hoa thường. Việc sửa và các thao tác trên hàng vẫn tác động vào đúng hàng bạn thấy, và chuyển một hàng sẽ đưa nó qua hàng đang hiện ngay cạnh. Hàng bạn chèn trong lúc đang lọc được hiện và được chọn, và vẫn hiện cho tới khi bạn đổi chữ lọc hoặc dấu phân cách. `Escape` xoá trống ô lọc, còn `Enter` quay về bảng.

Ô chỉ chứa đúng một địa chỉ `http` hoặc `https` là một link: `Cmd`-bấm (macOS) hoặc `Ctrl`-bấm vào chữ của nó để mở. Bấm thường thì chọn ô, bấm đúp thì sửa, như mọi ô khác. Sẽ không có gì mở ra nếu bảng sắp xếp lại, hoặc thay đổi theo cách khác, trong khoảng giữa lúc nhấn và lúc thả khiến dưới con trỏ lúc bạn thả là một hàng khác hoặc một địa chỉ khác.

Dòng dưới bảng đếm số hàng (không tính hàng tiêu đề) và số cột. Nút **Delimiter** trên dòng đó tách file theo dấu phẩy, chấm phẩy, tab hoặc dấu gạch đứng thay cho dấu Zode tự nhận ra; **Auto** quay lại dấu tự nhận. Lựa chọn này chỉ áp dụng cho khung nhìn đang mở và không đổi file.

Zode chỉ ghi lại đúng trường bạn sửa, và đặt nó trong dấu nháy khi nội dung mới cần vậy: phần còn lại của file giữ nguyên từng byte. Lưu từ bảng không định dạng file, nên không có gì bị cắt và không dòng trống cuối nào được thêm.

Vài điều nên biết:

- Nếu có thứ khác đổi hàng bạn đang thao tác trước khi bạn làm xong — một tab khác, agent, hay file được nạp lại từ đĩa — thay đổi của bạn không được ghi: bảng chỉ ghi vào hàng còn nguyên như lúc bạn chọn. Một thông báo cho biết điều đó và giữ lại nội dung bạn gõ, kèm nút để sao chép. Chọn lại ô để làm tiếp. Khi hàng tiêu đề bị đổi cũng vậy.
- Cũng vì thế mà có lúc một ô không mở ra: nếu hàng của nó hoặc hàng tiêu đề đã bị đổi trước khi bảng kịp hiện, bảng hiện nội dung mới và một thông báo cho biết cái gì đã đổi. Hãy mở lại ô.
- Vùng chọn bị bỏ chứ không nhảy sang chỗ khác: khi hàng của nó bị xoá hoặc thay, khi hàng tiêu đề hay số cột thay đổi, và khi hoàn tác hoặc làm lại làm thêm hay bớt cột.
- Tự động lưu chỉ lưu những gì đã được giữ. Ô còn đang mở thì chưa tính trong lúc bạn đang gõ; khi bạn rời khung hoặc cửa sổ, ô đó được giữ lại và, nếu tự động lưu đặt theo lúc đổi focus hoặc đổi cửa sổ, được lưu luôn.
- Trong bảng đang sắp xếp, vùng chọn đi theo hàng của nó. Khi một thay đổi đẩy hàng đó ra khỏi tầm nhìn, phím mũi tên hoặc `Enter` kế tiếp sẽ cuộn tới nó.
- Hoàn tác hoặc làm lại mà thêm hay bớt cột, đổi tiêu đề của cột đang sắp xếp, hoặc đổi chỗ cột đó với cột bên cạnh, sẽ bỏ sắp xếp.
- Không chuyển được hàng khi bảng đang sắp xếp, vì lúc đó bảng không hiện đúng thứ tự của file. Hãy bỏ sắp xếp trước.
- Hàng không còn chứa chữ lọc sau một thay đổi sẽ bị ẩn, và hàng bị ẩn thì không được chọn.
- Chọn dấu phân cách sẽ bỏ chọn và bỏ sắp xếp.
- Khi chuyển cột, độ rộng vẫn ở nguyên vị trí cũ: độ rộng không đi theo cột.
- Hàng có dấu nháy chưa đóng không đổi được từ bảng: không sửa được ô, không xoá hay chuyển được hàng, và không thêm được hàng sau nó. Khi file còn hàng như vậy thì cũng không thêm, chuyển hay xoá cột được. Một thông báo nói rõ lý do. Hãy đóng dấu nháy trong trình soạn thảo văn bản trước.
- Thay đổi nào khiến lần mở sau file bị đọc với dấu phân cách khác (ví dụ một giá trị toàn dấu chấm phẩy trong file tách bằng dấu phẩy) sẽ được ghi trong dấu nháy; nếu vẫn chưa đủ thì bị từ chối, kèm thông báo.
- File có hơn 500 cột chỉ hiện 500 cột đầu, kèm thông báo. Từ 500 cột trở lên, không chèn cột từ bảng được: hãy mở file dạng văn bản để thêm.
- Trong file tách bằng tab, trường cuối để trống do bảng ghi sẽ được lưu thành `""`.
- File lớn hơn 1 MiB được đọc ở chế độ nền, nên sau khi bạn sửa, bảng còn hiện giá trị cũ trong chốc lát. Thay đổi bạn làm trong lúc bảng đang đuổi theo sẽ chờ rồi mới được thực hiện; phím chuyển lặp lại khi một lệnh chuyển còn đang làm dở thì bị bỏ qua. Nếu file cứ đổi liên tục, được tải lại hoặc bảng bị đóng trước đó, những gì đang chờ bị huỷ và một thông báo nói lý do: "file cứ đổi liên tục", "file đã được tải lại trước đó" hoặc "bảng đã bị đóng trước đó".
- Hàng và cột được chuyển bằng menu hoặc bằng phím; chưa kéo thả được.
- File không sửa được, ví dụ trong dự án chỉ-đọc, vẫn hiện bảng nhưng không có ô sửa và menu.

## Markdown {#markdown}

Khi đang mở file Markdown, chạy `markdown: open preview` hoặc `markdown: open preview to the side`. Bấm vào một đoạn văn, tiêu đề, danh sách, bảng hay bất kỳ khối nào khác của trang đã dựng: khối đó mở ra trong một ô soạn thảo ngay tại chỗ, con trỏ nằm đúng nơi bạn bấm, phần còn lại của trang vẫn ở dạng đã dựng. Kéo chuột qua phần chữ đã dựng thì chọn chữ và không mở gì cả. `Escape`, bấm ra ngoài hoặc chuyển sang tab khác sẽ đóng khối và dựng lại nó.

Trang dùng font giao diện: chữ theo `ui_font_family`, `ui_font_size` và `ui_font_weight`, còn `buffer_font_size` không ảnh hưởng. Code giữ font và độ đậm của trình soạn thảo, và khối code khi mở ra sửa hiện ở cỡ chữ của trình soạn thảo. Phóng to, thu nhỏ trình soạn thảo trong phiên làm việc, như `Cmd-+` và `Cmd--` (`Ctrl-+` và `Ctrl--` trên Linux và Windows) mặc định vẫn làm, cũng phóng to, thu nhỏ trang; còn cỡ chữ được lưu vào `buffer_font_size` thì không.

Phía trên trang có một thanh công cụ:

- **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link** tác động lên phần chữ đang chọn trong khối đang mở. `Cmd-B` và `Cmd-I` (`Ctrl-B` và `Ctrl-I` trên Linux và Windows) làm hai việc đầu.
- **Body Text**, **Heading 1** tới **Heading 3**, **Bulleted List**, **Numbered List**, **Task List**, **Quote** đổi kiểu các dòng đang chọn.
- **Insert Code Block**, **Insert Table** và **Insert Divider** thêm một khối sau khối đang mở, hoặc ở cuối trang, rồi mở khối đó.
- **Insert Image** hỏi bạn một file ảnh rồi chèn link tới nó ở vị trí con trỏ (xem [Ảnh](#markdown-images)).

Ô đánh dấu của danh sách việc cần làm tích được ngay trên trang đã dựng, không cần mở khối. Hoàn tác và làm lại dùng được trong bản xem trước với các phím quen thuộc.

### Menu gạch chéo {#markdown-slash-menu}

Gõ `/` trên một dòng trống của khối đang mở để hiện menu những thứ đặt được ở đó: **Paragraph**, **Heading 1** tới **Heading 5**, **Bullet List**, **Numbered List**, **Task List**, **Quote**, **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link**, **Code Block**, **Table**, **Divider**, **Mermaid Diagram** và **Image**. Gõ tiếp để lọc theo tên hoặc theo một từ khác chỉ cùng thứ đó, ví dụ `/h4`, `/todo` hoặc `/flow`. Di chuyển bằng `Up` và `Down`, chọn bằng `Enter`, `Tab` hoặc bấm chuột. Thứ bạn chọn thế chỗ `/` cùng phần lọc, và một lần hoàn tác là gỡ được. `Escape` đóng menu và giữ nguyên chữ bạn đã gõ. Danh sách được chọn ngay dưới một dòng chữ sẽ có thêm một dòng trống phía trước. Lựa chọn mà dòng đó không nhận được, ví dụ chữ đậm bên trong địa chỉ của link, sẽ để nguyên những gì bạn gõ. Menu không mở khi trước đó có chữ khác, trong code, hoặc trong bảng.

### Bảng {#markdown-tables}

Bấm vào một ô của bảng để sửa: bảng mở ra dưới dạng lưới chứ không phải mã Markdown, con trỏ nằm trong ô đó. Mỗi thay đổi được ghi vào file ngay khi bạn làm, và chỉ ghi lại ô bạn đang ở. Có một trường hợp đổi nhiều hơn: trong bảng viết không có `|` ở hai bên ngoài, hàng nào có nội dung mới mà thiếu chúng thì không đọc được sẽ được thêm vào, và nếu vẫn chưa đủ thì mọi hàng đều được thêm.

- `Tab` và `Shift-Tab` sang ô kế tiếp và ô trước đó, đồng thời chọn chữ trong ô. `Tab` ở ô cuối thêm một hàng; `Shift-Tab` ở ô đầu đi lên khối phía trên.
- `Enter` xuống ô bên dưới. Ở hàng cuối, nó mở một khối mới dưới bảng.
- Các phím mũi tên sang ô bên cạnh khi tới mép của một ô, và sang khối phía trên hoặc phía dưới khi tới mép bảng.
- `Shift-Enter` xuống dòng trong một ô. Nó được ghi thành `<br>`, trang đã dựng hiện thành dấu ngắt dòng, cũng như với `<br/>` và `<br />`. Lưới chỉ ngắt dòng ở `<br>` và hiện hai dạng còn lại đúng như được viết.
- Dấu `|` bạn gõ được ghi thành `\|`, nên nó ở lại trong ô của mình.
- `Backspace` trong ô trống lùi về ô trước. Khi cả hàng trống, và cũng không có chữ nào sau cột cuối, nó xoá hàng, trừ khi đó là hàng tiêu đề; khi bảng chỉ còn một hàng tiêu đề trống, nó xoá bảng.
- `Escape` đóng bảng.

Nhấn chuột phải vào một ô để chèn hàng phía trên hoặc phía dưới, chèn cột ở một trong hai bên, hoặc xoá hàng, cột của ô đó hay cả bảng. Không xoá được hàng tiêu đề, và cũng không xoá được cột cuối cùng. Mỗi thao tác này là một bước hoàn tác, những gì bạn gõ trong một ô cũng vậy. Căn lề cột (`:---`, `:--:`, `---:`) được giữ nguyên, còn cột mới thì không có căn lề.

Một hàng có thể chứa nhiều ô hơn số tiêu đề của bảng. Lưới không hiện những ô đó: **Delete Column** để chúng nằm khuất ở chỗ cũ, còn **Delete Row** và **Delete Table** xoá luôn cả chúng.

Khi file thay đổi trong lúc một ô đang mở, do trình soạn thảo khác hoặc agent ghi vào, con trỏ vẫn ở đúng ô đó dù ô đã dời đi đâu. Khi không xác định được nó ở đâu, ví dụ hàng hoặc cột của nó bị xoá hay các dòng xung quanh bị viết lại, bảng sẽ đóng. Bảng bị thay đổi đó làm cho quá lớn đối với lưới (xem bên dưới) cũng đóng, kèm thông báo lý do. Menu mở trước một thay đổi như vậy sẽ thao tác đúng hàng và cột lúc nó được mở, hoặc không làm gì. Khi một thay đổi không ghi được, một thông báo cho biết và file được giữ nguyên.

Menu gạch chéo và ảnh không dùng được trong ô. Bảng nằm trong danh sách hoặc trích dẫn mở ra dưới dạng mã Markdown, bảng có hơn 2.000 ô hoặc 64 KB cũng vậy, vì lưới sẽ quá chậm với cỡ đó.

### Ảnh {#markdown-images}

Dán một ảnh hoặc một file ảnh đã sao chép, thả file ảnh vào bản xem trước, hoặc dùng **Insert Image** hay `/image`. Ảnh được lưu vào cùng thư mục với tài liệu và được chèn link bằng đường dẫn tương đối, dạng `![](name.png)`, khoảng trắng và các ký tự đặc biệt khác được escape.

- File được chọn hoặc thả vào giữ nguyên tên; ảnh dán được đặt tên là `zode-paste-` kèm một số tạo từ thời gian. Ảnh bitmap hoặc TIFF từ clipboard được lưu dạng PNG.
- Không có gì bị ghi đè: tên đã có người dùng thì thành `name copy.png`, rồi `name copy 2.png`, cứ thế tiếp.
- Link được chèn tại con trỏ của khối đang mở, hoặc ở cuối trang khi không có khối nào mở. Nó được đặt sau khối code chứ không vào trong, và bị từ chối khi khối code hoặc HTML phía trên chưa đóng. Hoàn tác gỡ link ra và để lại file.
- File lớn hơn 18 MB bị từ chối, mọi thứ không phải file thường như thư mục, pipe hay thiết bị cũng vậy.
- Không thêm được ảnh vào trong ô của bảng.
- Khi clipboard còn chứa cả chữ, như sau khi sao chép các ô của bảng tính, thì chữ được dán.
- Không thêm được ảnh trong dự án từ xa (SSH, WSL hoặc dự án chia sẻ mà bạn tham gia), hay vào tài liệu chưa được lưu thành file.

### Front matter và callout

Khối siêu dữ liệu nằm giữa hai dòng `---` hoặc `+++` ở ngay đầu file được hiện thành một hộp **Front Matter** nhã nhặn. Trong bản xem trước nó chỉ-đọc, nên hãy sửa bằng **Source**.

Một dòng `---` chỉ mở phần siêu dữ liệu khi nội dung theo sau đọc ra là YAML: một dòng `key:` hoặc một mục danh sách, hoặc dòng đóng ngay lập tức. Các dòng chú thích `#` được phép đứng trên khoá đầu tiên, xen giữa là các dòng trống; sau một dòng trống thì chỉ dòng `key:` mới tính, nên tiêu đề nằm trên danh sách vẫn là một slide. Ngoài các trường hợp đó, nó là đường kẻ ngang, nên file slide bắt đầu bằng `---` và `# Title` vẫn sửa được.

Trích dẫn có dòng đầu là `> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`, `> [!WARNING]` hoặc `> [!CAUTION]` được vẽ thành hộp màu mang nhãn đó. Bấm vào để sửa như mọi trích dẫn.

### Khối đang mở hiển thị gì

Khối đang mở là mã Markdown của bạn, vẽ bằng font của trang, với các ký tự định dạng sau được ẩn đi và hiệu ứng của chúng được thể hiện:

- `**` hoặc `__` của chữ đậm, `*` hoặc `_` của chữ nghiêng và `~~` của gạch ngang chữ;
- dấu backtick của code trong dòng;
- các dấu `#` của tiêu đề, tiêu đề được vẽ đúng cỡ của nó;
- `[` và `](address)` của link.

Khi con trỏ đi vào hoặc tới sát một trong số này, hoặc vùng chọn chạm tới, các ký tự của nó hiện lại để bạn sửa; con trỏ rời đi thì chúng lại ẩn. Việc ẩn không đổi gì trong file.

Mọi thứ còn lại giữ nguyên dạng mã nguồn:

- Khối là hoặc chứa khối code, HTML hay đường kẻ ngang được hiện hoàn toàn dưới dạng mã nguồn, bằng font của trình soạn thảo. Trong đó có danh sách hoặc trích dẫn chứa một trong các thứ này, hoặc chứa [bảng](#markdown-tables).
- Ảnh, dấu danh sách, ô đánh dấu việc cần làm, dấu `>` của trích dẫn, link kiểu tham chiếu, link tự động, chú thích, dòng nằm dưới tiêu đề kiểu `===` hoặc `---`, và dấu gạch chéo ngược luôn hiện.

### Di chuyển giữa các khối

Các phím đi tiếp sang khối bên cạnh:

- `Up` ở dòng đầu và `Down` ở dòng cuối sang khối phía trên hoặc phía dưới; `Left` ở đầu khối và `Right` ở cuối khối cũng vậy.
- `Enter` ở cuối đoạn văn, tiêu đề, đường kẻ ngang hoặc khối code đã đóng mở một khối mới bên dưới. Trong danh sách hoặc trích dẫn, nó tiếp tục như thường, và ở một mục trống thì thoát danh sách hay trích dẫn để sang khối mới.
- `Backspace` ở đầu khối xoá khối nếu khối trống, hoặc nối một đoạn văn vào khối phía trên. Ở chỗ mà nối sẽ làm hỏng Markdown, ví dụ bên dưới khối code, bảng hay callout chỉ có dòng `[!NOTE]`, con trỏ chỉ đi lên.

### Mã nguồn và bản xem trước

**Source**, ở bên trái thanh công cụ, đưa bạn sang trình soạn thảo văn bản của file, con trỏ nằm đúng chỗ như trong khối đang mở. Quay lại bằng nút xem trước của trình soạn thảo, hoặc `Cmd-Shift-V` (`Ctrl-Shift-V` trên Linux và Windows).

Vài điều nên biết:

- Đường kẻ ngang, và đoạn văn chỉ chứa một ảnh, không mở được bằng cách bấm. Hãy dùng phím mũi tên từ khối bên cạnh để tới chúng, hoặc sửa trong trình soạn thảo văn bản.
- Các nút định dạng không đụng vào code: chúng không làm gì trong khối code, hoặc khi vùng chọn có chứa khối code.
- Trong bảng, **Bold** và các kiểu chữ khác chỉ dùng được trong từng ô một. Các nút tiêu đề, danh sách và trích dẫn bị tắt trong lưới, và không làm gì ở bảng hiện dưới dạng mã nguồn.
- **Link** không làm gì với link kiểu tham chiếu (`[text][ref]`) hoặc link tự động (`<https://…>`).
- Mỗi nút tự kiểm kết quả của mình trước khi ghi. Nếu sau đó trang sẽ hiện ra khác với điều bạn yêu cầu — link bị hỏng, dòng dính vào dòng bên cạnh, danh sách biến thành code — thì nút không làm gì. Bạn sẽ gặp điều này trong địa chỉ của link, trong thẻ HTML, chú thích tham chiếu hoặc ký tự dạng `&amp;`, khi vắt qua mép đoạn code trong dòng, trên đường kẻ ngang, trên dòng định nghĩa chú thích, và khi vùng chọn bắt đầu hay kết thúc ngay sau dấu gạch chéo ngược.
- Bỏ tiêu đề, dấu danh sách hoặc trích dẫn khỏi một dòng sẽ thêm một dòng trống sau nó nếu không thì chữ của nó dính vào dòng bên dưới.
- Dòng định nghĩa link tham chiếu (`[ref]: https://…`) được mọi nút giữ nguyên.
- Nút danh sách chuyển một mục cùng với những gì thuộc về nó: mục con, các đoạn văn tiếp theo và code.
- Ngay sau khi chữ thay đổi, trang cần một chút để cập nhật. Bấm vào một khối hay ô đánh dấu trong lúc đó không có tác dụng; hãy bấm lại.
- Trong lúc một khối đang mở, chuyển giữa các kết quả tìm kiếm không cuộn trang.
- Bản xem trước nằm cạnh trình soạn thảo sẽ thành chỉ-đọc khi tab của trình soạn thảo đó bị đóng.
- Từ bản xem trước nằm cạnh trình soạn thảo chỉ dùng được **Save**; **Save As** và các lệnh lưu không định dạng thuộc về tab của trình soạn thảo.
- Tự động lưu không lưu phần gõ vào bản xem trước đã thay chỗ tab của trình soạn thảo; bạn cần tự lưu.
- Trong lúc một khối đang mở, link kiểu tham chiếu hoặc chú thích được định nghĩa ở chỗ khác trên trang hiện thành chữ thường.
- File chỉ-đọc chỉ có nút **Source** và **Preview** trên thanh công cụ, và các khối không mở được. Bấm đúp vào chữ của file để đặt con trỏ của trình soạn thảo văn bản ở đó.
