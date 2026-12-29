---
title: Developing Panels and File Views
description: "Add a dock panel or a view for a file type to a Zode extension, drawn from plain parts."
---

# Phát triển bảng và khung xem file {#developing-panels}

Extension có thể thêm bảng (panel) vào dock và thêm khung xem cho từng loại file.
Extension không tự vẽ gì cả: nó trả về một cây gồm các thành phần đơn giản như
chữ, nút bấm, bảng dữ liệu, rồi Zode vẽ ra. Không có HTML, không có script và
không chạm được vào cửa sổ.

Ví dụ đầy đủ nằm ở
[`extensions/panels-example`](https://github.com/tgiap04/zode/tree/develop/extensions/panels-example).

## Yêu cầu {#requirements}

Bảng cần phiên bản 0.9.0 của extension API. Bản này không có trên crates.io, bạn
lấy từ repository của Zode:

```toml
[dependencies]
zed_extension_api = { git = "https://github.com/tgiap04/zode" }
```

Bản Zode cũ hơn sẽ từ chối extension được build bằng phiên bản này. Extension
dùng nó cũng chưa thể đưa lên Extension Gallery; hãy cài bằng
{#action zode::InstallDevExtension}. Extension build cho các phiên bản API trước
vẫn chạy như cũ, không cần sửa gì.

## Khai báo {#manifest}

Liệt kê từng bảng và khung xem trong `extension.toml`:

```toml
[panels.todo]
name = "To Do"
icon = "list_todo"
side = "right"

[file_views.tally]
name = "Tally"
suffixes = ["tally"]
```

- `todo` và `tally` là ID mà code của bạn nhận được.
- `icon` là tên một
  [biểu tượng của Zode](https://github.com/tgiap04/zode/tree/develop/assets/icons),
  bỏ phần `.svg`. Có thể không khai báo.
- `side` là `left`, `right` hoặc `bottom`. Mặc định là `right`.
- `suffixes` là phần cuối của tên file mà khung xem nhận. Nếu nhiều khung xem
  cùng khớp một file, phần cuối dài nhất được chọn.

Mỗi extension có tối đa 8 bảng và 16 khung xem file.

## Vẽ một bảng {#drawing}

Cài đặt hàm `draw_panel`. Zode gọi hàm này khi bảng hiện lần đầu và sau mỗi sự
kiện, rồi vẽ cây mà bạn trả về:

```rust
use zed_extension_api::panels::{Button, Element, Event, TextField};
use zed_extension_api::{self as zed, ProjectStorage, Result};

struct Notes;

impl zed::Extension for Notes {
    fn new() -> Self {
        Self
    }

    fn draw_panel(
        &mut self,
        _panel_id: String,
        event: Option<Event>,
        storage: &ProjectStorage,
    ) -> Result<Element> {
        match event {
            Some(Event::Submitted(change)) => storage.set("note", &change.value)?,
            Some(Event::Pressed(_)) => storage.remove("note"),
            _ => {}
        }
        let note = storage.get("note").unwrap_or_default();
        Ok(Element::column([
            Element::heading("Note"),
            Element::text(note),
            Element::row([
                TextField::new("note").placeholder("New note").into(),
                Button::new("clear", "Clear").into(),
            ]),
        ]))
    }
}

zed::register_extension!(Notes);
```

Nếu bạn trả về lỗi, bảng sẽ hiện lỗi đó kèm nút `Reload`.

### Các thành phần {#parts}

| Thành phần                          | Vẽ ra                                        |
| ----------------------------------- | -------------------------------------------- |
| `Element::column`, `Element::row`   | Các thành phần con xếp dọc hoặc xếp ngang    |
| `Element::list`, `numbered_list`    | Các thành phần con dạng danh sách            |
| `Element::text`, `heading`          | Chữ thường                                   |
| `Element::styled_text`              | Chữ mờ, hoặc báo thành công, cảnh báo, lỗi   |
| `Element::markdown`                 | Markdown, không có HTML và hình ảnh          |
| `Element::code`                     | Khối code, tô màu theo ngôn ngữ              |
| `Element::table`                    | Bảng dữ liệu; mỗi hàng phải đủ ô cho mọi cột |
| `Element::progress`                 | Tiến độ, từ 0 đến 1                          |
| `Element::separator`                | Một đường kẻ                                 |
| `Button`, `TextField` và `Checkbox` | Thứ để bấm, điền hoặc đánh dấu               |

Nút bấm, ô nhập và ô đánh dấu cần một ID không trùng với thành phần nào khác
trong cây. Sự kiện gửi về sẽ kèm ID này.

### Sự kiện {#events}

| Sự kiện     | Khi nào được gửi                       |
| ----------- | -------------------------------------- |
| `Pressed`   | Một nút được bấm                       |
| `Changed`   | Chữ trong ô nhập thay đổi              |
| `Submitted` | Nhấn Enter trong ô nhập                |
| `Toggled`   | Một ô đánh dấu được đổi                |
| `Refresh`   | Nút làm mới được bấm                   |
| `None`      | Bảng được vẽ lần đầu, hoặc được vẽ lại |

Sự kiện đến lần lượt và đúng thứ tự. Khi code của bạn đang bận, các thay đổi của
cùng một ô nhập được gộp lại, chỉ gửi chữ mới nhất.

Ô nhập giữ nguyên chữ người dùng đã gõ, trừ khi bạn trả về `value` khác lần
trước. Sau `Submitted`, ô nhập luôn nhận `value` bạn trả về, nên hãy trả về chuỗi
rỗng để xoá ô.

### Vẽ lại {#redraw}

Muốn hiện thứ tự thay đổi theo thời gian, hãy xin một lần gọi nữa:

```rust
zed::panels::request_redraw("todo", 1000)?;
```

Tham số thứ hai là số mili giây cần chờ. Theo cách này Zode vẽ lại tối đa hai lần
mỗi giây, và chỉ khi bảng đang hiện trên màn hình.

## Vẽ một file {#file-views}

Cài đặt hàm `draw_file_view`. Hàm này nhận nội dung của file, còn lại giống
`draw_panel`:

```rust
fn draw_file_view(
    &mut self,
    _view_id: String,
    text: String,
    _event: Option<Event>,
    _storage: &ProjectStorage,
) -> Result<Element> {
    Ok(Element::text(format!("{} lines", text.lines().count())))
}
```

Hàm được gọi lại khi nội dung thay đổi. Khung xem không sửa được file, và cũng
không được biết tên file.

## Lưu trạng thái {#state}

`ProjectStorage` lưu chữ theo khoá, tách riêng cho từng dự án và từng extension. Dự án
được nhận ra theo thư mục đầu tiên, nên thêm thư mục về sau cũng không sao. Nó có `get`, `set`, `remove` và `keys`. Zode xoá tất cả khi extension
bị gỡ.

Hãy lưu ở đó mọi thứ bạn cần dùng lại. Khi extension bị lỗi hoặc trả lời quá lâu,
Zode khởi động lại nó, và những gì nằm trong bộ nhớ sẽ mất.

## Giới hạn {#limits}

| Mục                                   | Giới hạn           |
| ------------------------------------- | ------------------ |
| Thời gian trả lời một lần gọi         | 10 giây            |
| Số lần gọi                            | 20 lần mỗi giây    |
| Số thành phần trong cây, kể cả ô bảng | 2.000              |
| Số tầng lồng nhau                     | 16                 |
| Chữ trong một thành phần, trừ bảng    | 64 KB              |
| Chữ trong cả cây                      | 512 KB             |
| Chữ gửi đi từ một ô nhập              | 16 KB              |
| Kích thước file cho khung xem         | 1 MB               |
| `ProjectStorage`, cho mỗi dự án       | 256 KB, 1.000 khoá |
| Một khoá và một giá trị trong kho lưu | 256 byte và 64 KB  |

Cây vượt giới hạn sẽ không được vẽ, và bảng cho biết đã vượt giới hạn nào. `set`
trả về lỗi khi kho lưu đã đầy, hoặc khi không đọc được những gì
đã lưu.
