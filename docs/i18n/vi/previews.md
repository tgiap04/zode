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

Nhấn chuột phải vào một ô, một tiêu đề hoặc số thứ tự hàng để chèn hàng phía trên hoặc phía dưới, xoá hàng, chèn cột bên trái hoặc bên phải, hoặc xoá cột.

Zode chỉ ghi lại đúng trường bạn sửa, và đặt nó trong dấu nháy khi nội dung mới cần vậy: phần còn lại của file giữ nguyên từng byte. Lưu từ bảng không định dạng file, nên không có gì bị cắt và không dòng trống cuối nào được thêm.

Vài điều nên biết:

- Nếu có thứ khác đổi hàng bạn đang thao tác trước khi bạn làm xong — một tab khác, agent, hay file được nạp lại từ đĩa — thay đổi của bạn không được ghi: bảng chỉ ghi vào hàng còn nguyên như lúc bạn chọn. Một thông báo cho biết điều đó và giữ lại nội dung bạn gõ, kèm nút để sao chép. Chọn lại ô để làm tiếp. Khi hàng tiêu đề bị đổi cũng vậy.
- Cũng vì thế mà có lúc một ô không mở ra: nếu hàng của nó hoặc hàng tiêu đề đã bị đổi trước khi bảng kịp hiện, bảng hiện nội dung mới và một thông báo cho biết cái gì đã đổi. Hãy mở lại ô.
- Vùng chọn bị bỏ chứ không nhảy sang chỗ khác: khi hàng của nó bị xoá hoặc thay, khi hàng tiêu đề hay số cột thay đổi, và khi hoàn tác hoặc làm lại làm thêm hay bớt cột.
- Tự động lưu chỉ lưu những gì đã được giữ. Ô còn đang mở thì chưa tính trong lúc bạn đang gõ; khi bạn rời khung hoặc cửa sổ, ô đó được giữ lại và, nếu tự động lưu đặt theo lúc đổi focus hoặc đổi cửa sổ, được lưu luôn.
- Trong bảng đang sắp xếp, vùng chọn đi theo hàng của nó. Khi một thay đổi đẩy hàng đó ra khỏi tầm nhìn, phím mũi tên hoặc `Enter` kế tiếp sẽ cuộn tới nó.
- Hoàn tác hoặc làm lại mà thêm hay bớt cột sẽ bỏ sắp xếp.
- Hàng có dấu nháy chưa đóng không sửa được từ bảng: không sửa được ô, không xoá được hàng, và không thêm được hàng sau nó. Khi file còn hàng như vậy thì cũng không thêm hay xoá cột được. Một thông báo nói rõ lý do. Hãy đóng dấu nháy trong trình soạn thảo văn bản trước.
- Thay đổi nào khiến lần mở sau file bị đọc với dấu phân cách khác (ví dụ một giá trị toàn dấu chấm phẩy trong file tách bằng dấu phẩy) sẽ được ghi trong dấu nháy; nếu vẫn chưa đủ thì bị từ chối, kèm thông báo.
- File có hơn 500 cột chỉ hiện 500 cột đầu, kèm thông báo. Từ 500 cột trở lên, không chèn cột từ bảng được: hãy mở file dạng văn bản để thêm.
- Trong file tách bằng tab, trường cuối để trống do bảng ghi sẽ được lưu thành `""`.
- Với file lớn, bảng còn hiện giá trị cũ trong chốc lát sau khi bạn sửa.
- Chưa kéo được hàng và cột sang vị trí khác.
- File không sửa được, ví dụ trong dự án chỉ-đọc, vẫn hiện bảng nhưng không có ô sửa và menu.

## Markdown {#markdown}

Khi đang mở file Markdown, chạy `markdown: open preview` hoặc `markdown: open preview to the side`. Nhấn đúp vào một đoạn văn, tiêu đề, danh sách, bảng hay bất kỳ khối nào của trang đã dựng: mã Markdown của khối đó mở ra trong một ô soạn thảo ngay tại chỗ, phần còn lại của trang vẫn ở dạng đã dựng. `Escape`, nhấn ra ngoài hoặc chuyển sang tab khác sẽ đóng khối và dựng lại nó.

Trang dùng font giao diện: chữ theo `ui_font_family`, `ui_font_size` và `ui_font_weight`, còn `buffer_font_size` không ảnh hưởng. Code giữ font và độ đậm của trình soạn thảo, và khối code khi mở ra sửa hiện ở cỡ chữ của trình soạn thảo. Phóng to, thu nhỏ trình soạn thảo trong phiên làm việc, như `Cmd-+` và `Cmd--` (`Ctrl-+` và `Ctrl--` trên Linux và Windows) mặc định vẫn làm, cũng phóng to, thu nhỏ trang; còn cỡ chữ được lưu vào `buffer_font_size` thì không.

Phía trên trang có một thanh công cụ:

- **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link** tác động lên phần chữ đang chọn trong khối đang mở. `Cmd-B` và `Cmd-I` (`Ctrl-B` và `Ctrl-I` trên Linux và Windows) làm hai việc đầu.
- **Body Text**, **Heading 1** tới **Heading 3**, **Bulleted List**, **Numbered List**, **Task List**, **Quote** đổi kiểu các dòng đang chọn.
- **Insert Code Block**, **Insert Table** và **Insert Divider** thêm một khối sau khối đang mở, hoặc ở cuối trang, rồi mở khối đó.

Ô đánh dấu của danh sách việc cần làm tích được ngay trên trang đã dựng, không cần mở khối. Hoàn tác và làm lại dùng được trong bản xem trước với các phím quen thuộc.

Vài điều nên biết:

- Đường kẻ ngang, và đoạn văn chỉ chứa một ảnh, không mở được bằng nhấn đúp. Hãy sửa chúng trong trình soạn thảo văn bản.
- Các nút định dạng không đụng vào code: chúng không làm gì trong khối code, hoặc khi vùng chọn có chứa khối code.
- Trong bảng, **Bold** và các kiểu chữ khác chỉ dùng được trong từng ô một. Các nút tiêu đề, danh sách và trích dẫn không làm gì ở đó.
- **Link** không làm gì với link kiểu tham chiếu (`[text][ref]`) hoặc link tự động (`<https://…>`).
- Mỗi nút tự kiểm kết quả của mình trước khi ghi. Nếu sau đó trang sẽ hiện ra khác với điều bạn yêu cầu — link bị hỏng, dòng dính vào dòng bên cạnh, danh sách biến thành code — thì nút không làm gì. Bạn sẽ gặp điều này trong địa chỉ của link, trong thẻ HTML, chú thích tham chiếu hoặc ký tự dạng `&amp;`, khi vắt qua mép đoạn code trong dòng, trên đường kẻ ngang, trên dòng định nghĩa chú thích, và khi vùng chọn bắt đầu hay kết thúc ngay sau dấu gạch chéo ngược.
- Bỏ tiêu đề, dấu danh sách hoặc trích dẫn khỏi một dòng sẽ thêm một dòng trống sau nó nếu không thì chữ của nó dính vào dòng bên dưới.
- Dòng định nghĩa link tham chiếu (`[ref]: https://…`) được mọi nút giữ nguyên.
- Nút danh sách chuyển một mục cùng với những gì thuộc về nó: mục con, các đoạn văn tiếp theo và code.
- Ngay sau khi chữ thay đổi, trang cần một chút để cập nhật. Nhấn đúp hoặc bấm vào ô đánh dấu trong lúc đó không có tác dụng; hãy bấm lại.
- Trong lúc một khối đang mở, chuyển giữa các kết quả tìm kiếm không cuộn trang.
- Bản xem trước nằm cạnh trình soạn thảo sẽ thành chỉ-đọc khi tab của trình soạn thảo đó bị đóng.
- Từ bản xem trước nằm cạnh trình soạn thảo chỉ dùng được **Save**; **Save As** và các lệnh lưu không định dạng thuộc về tab của trình soạn thảo.
- Tự động lưu không lưu phần gõ vào bản xem trước đã thay chỗ tab của trình soạn thảo; bạn cần tự lưu.
- Trong lúc một khối đang mở, link kiểu tham chiếu hoặc chú thích được định nghĩa ở chỗ khác trên trang hiện thành chữ thường.
- File chỉ-đọc không có thanh công cụ và các khối không mở được.
