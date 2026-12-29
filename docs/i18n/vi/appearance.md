---
title: Appearance and Visual Customization - Zode
description: Customize Zode's themes, fonts, icons, UI density, and other visual settings to match your preferences.
---

# Giao diện

Tuỳ chỉnh giao diện của Zode cho hợp ý bạn. Hướng dẫn này nói về giao diện (theme), font, biểu tượng và các cài đặt hiển thị khác.

Về cách hệ thống cài đặt hoạt động, xem [All Settings](./reference/all-settings.md).

## Tuỳ biến Zode trong 5 phút

Cách biến Zode thành nơi quen thuộc:

1. **Chọn sáng hay tối**: Zode có hai giao diện (theme), Zode Dark và Zode Light, và mặc định theo hệ thống của bạn. Đặt `theme.mode` là `"light"` hoặc `"dark"` để không theo hệ thống nữa.

2. **Đổi nhanh chế độ sáng/tối**: Nhấn {#kb theme::ToggleMode}. Phím này đổi `theme.mode` trong file cài đặt của bạn.

3. **Đặt font**: Mở Settings Editor bằng {#kb zode::OpenSettings} và tìm `buffer_font_family`. Đặt thành font lập trình bạn thích.

4. **Chỉnh cỡ chữ**: Trong cùng Settings Editor, tìm `buffer_font_size` và `ui_font_size` để chỉnh cỡ chữ của trình soạn thảo và giao diện.

Xong rồi. Giờ bạn đã có một Zode mang dấu ấn riêng.

## Giao diện (Themes)

Zode có hai giao diện dựng sẵn, Zode Dark và Zode Light. Không có bộ chọn giao diện, và giao diện từ extension không được nạp. Mặc định Zode chuyển giữa hai giao diện theo chế độ sáng/tối của hệ thống:

```json [settings]
{
  "theme": {
    "mode": "system",
    "light": "Zode Light",
    "dark": "Zode Dark"
  }
}
```

Phần ghi đè màu trong `theme_overrides` không còn tác dụng; chỉ `background.appearance` và các hiệu ứng cửa sổ (độ trong suốt, vibrancy, ảnh nền) vẫn áp dụng.

→ [Tài liệu về Themes](./themes.md)

## Icon Themes

Biểu tượng file và thư mục trong Project Panel và các tab là bộ Zode Icons có sẵn, tô màu theo loại file, đổi theo giao diện sáng/tối, và không đổi được — không có Icon Theme Selector, và icon theme nào khác cũng không có hiệu lực.

→ [Tài liệu về Icon Themes](./icon-themes.md)

## Font

Zode dùng bốn setting font cho các ngữ cảnh khác nhau:

| Setting                  | Dùng cho                                          |
| ------------------------ | ------------------------------------------------- |
| `buffer_font_family`     | Chữ trong trình soạn thảo                         |
| `ui_font_family`         | Thành phần giao diện                              |
| `terminal.font_family`   | [Terminal](./terminal.md)                         |
| `data_tools.font_family` | Docker và Database: ô bảng, Inspect, Stats, ô SQL |

Mặc định là Inter cho giao diện, cỡ 16 pt, và JetBrains Mono cho trình soạn thảo (13 pt, độ đậm 400) và terminal (12 pt). Cả hai đi kèm Zode nên trông giống nhau trên mọi nền tảng. Ví dụ cấu hình:

```json [settings]
{
  "buffer_font_family": "JetBrains Mono",
  "buffer_font_size": 14,
  "ui_font_family": "Inter",
  "ui_font_size": 16,
  "terminal": {
    "font_family": "JetBrains Mono",
    "font_size": 14
  }
}
```

`data_tools.font_family` mặc định để trống, nghĩa là bảng Docker và Database
dùng font của terminal, và font của trình soạn thảo nếu terminal không đặt font.
Đặt giá trị này để hai bảng đó có font riêng; setting cũng nằm ở
**Appearance → Database & Docker Font** trong cửa sổ Settings:

```json [settings]
{
  "data_tools": {
    "font_family": "Berkeley Mono"
  }
}
```

### Ligature của font

Để tắt ligature của font:

```json [settings]
{
  "buffer_font_features": {
    "calt": false
  }
}
```

### Chiều cao dòng

Chỉnh khoảng cách dòng bằng `buffer_line_height`:

- `"comfortable"` — tỉ lệ 1.618
- `"standard"` — tỉ lệ 1.3
- `{ "custom": 1.75 }` — tỉ lệ tuỳ chọn (mặc định của Zode cho trình soạn thảo; terminal mặc định là `{ "custom": 1.6 }`)

## Làm lại từ đầu

Để bỏ mọi thay đổi bạn đã làm trong cài đặt, chạy `zode::ResetAllSettings` hoặc bấm **Reset All Settings** trong cửa sổ Settings. Zode sao lưu trước. Xem [Cấu hình Zode](./configuring-zode.md#reset-all-settings).

## Thành phần giao diện

Zode cho điều khiển rộng rãi các thành phần giao diện, gồm:

- **Thanh tab** — Hiện/ẩn, nút điều hướng, biểu tượng file, trạng thái git
- **Thanh trạng thái** — Bộ chọn ngôn ngữ, vị trí con trỏ, kiểu xuống dòng, [mức dùng agent](./agent-usage.md)
- **Thanh cuộn** — Hiển thị, chỉ báo git diff, kết quả tìm kiếm
- **Minimap** — Hiển thị tổng quan mã
- **Gutter** — Số dòng, chỉ báo gập, breakpoint
- **Các bảng** — Kích thước Project Panel; kích thước và neo của Terminal (Project Panel luôn neo bên phải, đối diện project rail, và không di chuyển được)

→ [Tài liệu Visual Customization](./visual-customization.md) cho mọi cài đặt thành phần giao diện

## Project Rail

Mỗi dự án đang mở có một ô vuông trên thanh dọc bên trái. Bấm một ô
để chuyển sang dự án đó; bấm phải để mở menu riêng của nó:

- **Open Project in New Window** — chuyển dự án ra khỏi cửa sổ này. Chỉ
  hiện khi có nhiều hơn một dự án đang mở, vì nếu không thì cửa sổ
  nó chuyển tới chính là cửa sổ này.
- **Reveal in Finder** / **Copy Project Path** — dự án mở từ nhiều
  thư mục sẽ chép tất cả, mỗi thư mục một dòng.
- **Change Initials…** — hai chữ cái vẽ trên ô vuông. Hữu ích khi hai
  dự án rút gọn ra cùng chữ cái đầu. Việc này chỉ đổi ô vuông: tên
  dự án, đường dẫn và tiêu đề cửa sổ không bị đụng tới.
- **Change Colour…** — chọn màu cho ô vuông, xem trước ngay trên ô
  trong lúc bạn chọn. **Use Default** trả về màu của giao diện. Các
  chữ tự đổi giữa sáng và tối để vẫn đọc rõ trên
  màu bạn chọn.
- **Remove Project** — gỡ dự án khỏi cửa sổ này. Không có gì trên đĩa
  bị đụng tới và dự án vẫn ở trong danh sách gần đây của bạn.

Có thể **kéo các ô để sắp xếp lại**, và thứ tự được nhớ giữa các
phiên. Dự án mới mở vẫn xuất hiện ở trên cùng. Kéo một ô ra khỏi
thanh hẳn sẽ chuyển dự án đó sang cửa sổ mới — cả việc đó lẫn **Remove**
đều hỏi xác nhận trước, vì cả hai đều gỡ dự án khỏi cửa sổ này.

Con số ở góc trên bên phải của một ô đếm các tab agent Claude của dự án
đó đang chờ bạn: hộp thoại cấp quyền đang hiện, hoặc một câu trả lời đã xong
mà bạn chưa xem. Focus vào tab sẽ xoá loại thứ hai. Con số
hiện **99+** khi trên chín mươi chín, và rê chuột lên ô sẽ nêu số chính xác. Các agent khác (Codex, OpenCode, Copilot) và các tab Zode
không theo dõi thì không được đếm. Chấm báo dự án đang đánh chỉ mục lại sau
khi thức dậy nằm ở góc dưới bên phải.

### Agent trên rail

Mọi agent dùng chung một nút **Agents**. Bấm vào là mở agent bạn dùng gần nhất.
Chuột phải vào nút để thấy mọi agent đã cài trên máy, mỗi agent có **New Session**
và, nếu agent có chế độ đó, **Without Permission Prompts**.
Cuối menu là **Settings**, mở thẳng tới hai cài đặt dưới đây.

`rail_agents` quyết định cú bấm mở gì:

```json [settings]
{
  "rail_agents": {
    "default_agent": "codex",
    "default_mode": "normal"
  }
}
```

- `default_agent` — `"last_used"` (mặc định), `"claude"`, `"codex"`,
  `"antigravity"`, `"copilot"`, `"opencode"`, `"droid"`, `"pi"`, `"gemini"`,
  `"cursor"`, `"amp"`, `"goose"` hoặc `"qwen_code"`. Agent đã bị gỡ khỏi rail thì
  quay về agent dùng gần nhất, hoặc agent đầu tiên trên rail.
- `default_mode` — `"normal"` (mặc định) giữ các lời hỏi quyền của agent.
  `"without_permission_prompts"` mở phiên mới không hỏi quyền, tức agent tự làm
  mà không hỏi; chỉ bật khi bạn thật sự muốn vậy. Cài đặt này chỉ áp dụng khi cú
  bấm mở phiên mới: agent đang mở thì vẫn hiện như cũ, còn agent được mở thay,
  vì agent trong
  `default_agent` đã bị gỡ khỏi rail, thì vẫn hỏi quyền. Giống như từ menu,
  Zode từ chối mở nếu bản agent đã cài không xác nhận được cờ cho chế độ này.

Chân rail chỉ còn Settings và Account. **Open Project** là hàng cuối của danh
sách project, còn danh sách project thì ẩn/hiện từ menu chuột phải của rail (hoặc
{#kb multi_workspace::ToggleWorkspaceSidebar}).

### Chọn nút hiện trên rail

Chuột phải vào chỗ trống trên rail, hoặc vào một nút, để thấy danh sách mọi nút
rail có thể hiện. Bỏ tick để gỡ nút khỏi rail, tick lại để nó quay về;
khối nào bị gỡ hết nút thì biến mất. Ô project và
nút agent vẫn giữ menu chuột phải riêng. Lựa chọn được lưu ở
`hidden_rail_buttons`:

```json [settings]
{
  "hidden_rail_buttons": ["containers", "github"]
}
```

## Tiếp theo

- [All Settings](./reference/all-settings.md) — Tài liệu tham khảo đầy đủ về cài đặt
- [Key bindings](./key-bindings.md) — Tuỳ chỉnh phím tắt
- [Vim Mode](./vim.md) — Bật soạn thảo theo chế độ
