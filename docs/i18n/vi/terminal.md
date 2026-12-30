---
title: Built-in Terminal - Zode
description: Zode's integrated terminal with multiple instances, custom shells, and deep editor integration.
---

# Terminal

Zode có sẵn trình giả lập terminal, hỗ trợ nhiều terminal cùng lúc, shell tuỳ chỉnh và tích hợp sâu với trình soạn thảo.

## Mở terminal

| Thao tác                | macOS        | Linux/Windows |
| ----------------------- | ------------ | ------------- |
| Bật/tắt bảng terminal   | `` Ctrl+` `` | `` Ctrl+` ``  |
| Mở terminal mới         | `Ctrl+~`     | `Ctrl+~`      |
| Mở terminal ở vùng giữa | Bảng lệnh    | Bảng lệnh     |

Bạn cũng có thể mở terminal từ bảng lệnh (command palette) bằng `terminal panel: toggle` hoặc `workspace: new terminal`.

### Bảng terminal và terminal ở vùng giữa

Terminal có thể mở ở hai nơi:

- **Bảng terminal** — Gắn ở dưới (mặc định), trái hoặc phải của workspace. Bật/tắt bằng `` Ctrl+` ``.
- **Khung giữa** — Mở như một tab thường cạnh các file. Dùng `workspace: new center terminal` từ bảng lệnh.

## Làm việc với nhiều terminal

Tạo thêm terminal bằng `Cmd+N` (macOS) hoặc `Ctrl+N` (Linux/Windows) khi đang focus ở bảng terminal. Mỗi terminal hiện thành một tab trong bảng.

Chia terminal theo chiều ngang bằng `Cmd+D` (macOS) hoặc `Ctrl+Shift+5` (Linux/Windows).

## Terminal vẫn chạy tiếp {#terminals-that-keep-running}

> Tính năng này đang thử nghiệm và mặc định tắt.

Bật `terminal.keep_running` thì khi bạn thoát Zode, terminal vẫn chạy tiếp cùng mọi thứ đang chạy trong đó. Mở lại Zode, mỗi tab hiện đúng shell cũ, còn nguyên lịch sử cuộn:

```json [settings]
{
  "terminal": {
    "keep_running": true
  }
}
```

Các terminal này do một tiến trình Zode thứ hai, không cửa sổ, chạy. Đó cũng là tiến trình chạy các [agent vẫn chạy tiếp](./managing-agents.md#agents-that-keep-running), và nó tự thoát khi không còn gì để chạy.

- Đóng tab vẫn kết thúc terminal và thứ đang chạy trong đó. Đóng cửa sổ hoặc thoát Zode thì không, và Zode cũng không hỏi.
- Cài đặt có tác dụng với terminal mở sau đó. Tắt đi không làm các terminal đang chạy kết thúc.
- Tối đa hai megabyte đầu ra gần nhất được hiện lại. Những gì in ra trước đó thì mất.
- Mỗi terminal chỉ hiện ở một tab. Nếu terminal của tab đang mở ở một Zode khác, hoặc đã kết thúc, tab mở shell mới trong cùng thư mục và báo điều đó ở dòng đầu.
- Terminal không sống qua việc đăng xuất hay khởi động lại máy. Cập nhật Zode trong lúc chúng chạy có thể kết thúc chúng.
- Tối đa 64 terminal được giữ chạy. Terminal mở thêm vẫn dùng bình thường nhưng kết thúc cùng Zode, và dòng đầu của nó nói rõ như vậy.

Trang **Background** trong Manage Agents (`agent: manage agents`) liệt kê các terminal này, kể cả terminal không có tab nào, kèm chương trình đang chạy và thư mục. **Open** mở terminal trong dự án của nó, **Stop** kết thúc nó.

Những terminal sau luôn kết thúc cùng Zode:

- terminal của dự án từ xa (SSH, WSL và container)
- terminal chạy task
- terminal mở từ nơi khác ngoài bảng terminal và vùng soạn thảo, chẳng hạn bằng lệnh `zode`

Terminal của dự án từ xa không giữ chạy được vì shell của nó gắn với kết nối mà Zode đang mở tới máy kia (chẳng hạn `ssh` hay `docker exec`), và kết nối đó đóng khi bạn thoát Zode.

## Cấu hình shell

Theo mặc định, Zode dùng shell mặc định của hệ thống (từ `/etc/passwd` trên các hệ Unix). Để dùng shell khác:

```json [settings]
{
  "terminal": {
    "shell": {
      "program": "/bin/zsh"
    }
  }
}
```

Để truyền đối số cho shell:

```json [settings]
{
  "terminal": {
    "shell": {
      "with_arguments": {
        "program": "/bin/bash",
        "args": ["--login"]
      }
    }
  }
}
```

## Thư mục làm việc

Điều khiển nơi các terminal mới bắt đầu:

| Giá trị                                       | Hành vi                                                                                                 |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `"current_file_directory"`                    | Dùng thư mục của file hiện tại, nếu không có thì dùng thư mục dự án, rồi dự án đầu tiên trong workspace |
| `"current_project_directory"`                 | Dùng thư mục dự án của file hiện tại (mặc định)                                                         |
| `"first_project_directory"`                   | Dùng dự án đầu tiên trong workspace của bạn                                                             |
| `"always_home"`                               | Luôn bắt đầu ở thư mục home của bạn                                                                     |
| `{ "always": { "directory": "~/projects" } }` | Luôn bắt đầu ở một thư mục cụ thể                                                                       |

```json [settings]
{
  "terminal": {
    "working_directory": "first_project_directory"
  }
}
```

## Biến môi trường

Thêm biến môi trường cho mọi phiên terminal:

```json [settings]
{
  "terminal": {
    "env": {
      "EDITOR": "zode --wait",
      "MY_VAR": "value"
    }
  }
}
```

> **Mẹo:** Dùng `:` để ngăn cách nhiều giá trị trong một biến: `"PATH": "/custom/path:$PATH"`

### Nhận diện môi trường ảo Python

Zode có thể tự động kích hoạt môi trường ảo Python khi mở terminal. Theo mặc định, nó tìm các thư mục `.env`, `env`, `.venv` và `venv`:

```json [settings]
{
  "terminal": {
    "detect_venv": {
      "on": {
        "directories": [".venv", "venv"],
        "activate_script": "default"
      }
    }
  }
}
```

Tuỳ chọn `activate_script` hỗ trợ `"default"`, `"csh"`, `"fish"` và `"nushell"`.

Để tắt việc nhận diện môi trường ảo:

```json [settings]
{
  "terminal": {
    "detect_venv": "off"
  }
}
```

## Phông chữ và giao diện

Terminal có thể dùng phông chữ khác với trình soạn thảo:

```json [settings]
{
  "terminal": {
    "font_family": "JetBrains Mono",
    "font_size": 14,
    "font_features": {
      "calt": false
    },
    "line_height": "comfortable"
  }
}
```

Các tuỳ chọn chiều cao dòng:

- `"comfortable"` — tỷ lệ 1.618, dễ đọc
- `"standard"` — tỷ lệ 1.3, phù hợp hơn cho ứng dụng TUI có ký tự vẽ khung (mặc định)
- `{ "custom": 1.5 }` — Tỷ lệ tuỳ chọn

Terminal mà tab agent chạy CLI có setting riêng là `agent_line_height`, nhận cùng các giá trị trên và cũng mặc định `"standard"`.

Bảng Docker và Database theo phông terminal, trừ khi bạn đặt `data_tools.font_family`; xem [Giao diện](./appearance.md).

### Con trỏ

Cấu hình giao diện con trỏ:

```json [settings]
{
  "terminal": {
    "cursor_shape": "bar",
    "blinking": "on"
  }
}
```

Hình dạng con trỏ: `"block"`, `"bar"`, `"underline"`, `"hollow"`

Tuỳ chọn nhấp nháy: `"off"`, `"terminal_controlled"` (mặc định), `"on"`

### Độ tương phản tối thiểu

Zode điều chỉnh màu terminal để giữ độ dễ đọc. Giá trị mặc định `45` đảm bảo chữ luôn nhìn rõ. Đặt `0` để tắt việc chỉnh tương phản và dùng đúng màu của giao diện (theme):

```json [settings]
{
  "terminal": {
    "minimum_contrast": 0
  }
}
```

### Bảng màu từ Ghostty, Kitty và Warp {#color-schemes-from-ghostty-and-warp}

Terminal lấy màu từ giao diện (theme) của Zode. Nếu bạn muốn giữ bộ màu đang dùng ở Ghostty, Kitty hoặc Warp, hãy nhập chúng vào. Bảng màu chỉ đổi riêng terminal: nền, chữ, con trỏ, vùng chọn và 16 màu ANSI. Phần còn lại của Zode vẫn theo giao diện.

Chạy `terminal: import color scheme` từ command palette. Danh sách gồm:

- theme mà file cấu hình Ghostty của bạn chỉ tới, cùng các màu đặt ngay trong file đó
- các màu trong `kitty.conf` của bạn và trong những file nó include
- các theme trong thư mục theme của Ghostty và Warp
- **Choose a file…**, dành cho theme bạn để ở chỗ khác

Chọn một mục thì Zode lưu nó vào settings theo tên và dùng luôn. Bảng màu tối được chọn cho lúc Zode ở chế độ tối, bảng màu sáng cho lúc Zode ở chế độ sáng. Vì vậy nhập một bảng màu sáng khi Zode đang tối thì chưa thấy gì đổi cho tới khi bạn chuyển chế độ; thông báo hiện sau khi nhập cho biết nó được gán cho chế độ nào.

Chạy `terminal: select color scheme` để đổi giữa các bảng màu đã nhập, hoặc quay về màu của giao diện.

Bảng màu đã nhập nằm trong settings, nơi bạn cũng có thể tự viết hay sửa một bảng màu:

```json [settings]
{
  "terminal": {
    "color_schemes": {
      "Tokyo Night": {
        "background": "#1a1b26",
        "foreground": "#c0caf5",
        "red": "#f7768e"
      }
    },
    "color_scheme": { "dark": "Tokyo Night" }
  }
}
```

Một bảng màu có thể đặt `background`, `foreground`, `cursor`, `selection_background`, tám màu `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white` và các bản `bright_` của chúng. Màu nào không đặt thì giữ màu của giao diện.

Zode tìm theme ở:

- **Ghostty** — `~/.config/ghostty/config` (hoặc `config.ghostty`) và `~/.config/ghostty/themes`; trên macOS còn có `~/Library/Application Support/com.mitchellh.ghostty` và các theme đi kèm trong `Ghostty.app`; trên Linux còn có `/usr/share/ghostty/themes`. Trên Windows còn có `%LOCALAPPDATA%\ghostty`, trừ khi đã đặt `XDG_CONFIG_HOME`, và `%APPDATA%\ghostty` khi không thư mục nào khác có file cấu hình.
- **Kitty** — `kitty.conf` đầu tiên tìm thấy trong `$XDG_CONFIG_HOME/kitty`, `~/.config/kitty` và, trên macOS, `~/Library/Preferences/kitty`. `KITTY_CONFIG_DIRECTORY` thay cho tất cả các chỗ đó. Trên Windows, Zode không tìm. File theme của Kitty chọn bằng **Choose a file…** cũng dùng được.
- **Warp** — `~/.warp/themes` trên macOS, `~/.local/share/warp-terminal/themes` trên Linux, `%APPDATA%\warp\Warp\data\themes` trên Windows.

File cấu hình Ghostty của bạn có thể chỉ theme bằng đường dẫn, và đó phải là file trên máy này: đường dẫn mạng như `\\server\share\…` bị từ chối. File bạn chọn bằng **Choose a file…** chỉ được gọi theme bằng tên trần, và Zode tìm tên đó trong các thư mục theme.

Những thứ không mang sang được:

- Vùng chọn được vẽ trong suốt như mọi vùng chọn khác của Zode, nên trông nhạt hơn ở Ghostty. Màu chữ của vùng chọn được lưu nhưng chưa dùng.
- Dấu `#` ở đầu tên theme.
- Từ Ghostty: màu ghi bằng tên (`black`) thay vì mã hex, các ô palette trên 15, và file được kéo vào bằng `config-file`.
- Từ Kitty: màu ghi bằng tên hoặc dạng `rgb:` thay vì mã hex, và số thứ tự màu trên 15. `include` tương đối được tìm cạnh file chứa nó, và chỉ được đi theo khi nằm trong thư mục của `kitty.conf` hoặc, với file được dẫn tới bởi một include tuyệt đối hay `~/`, trong thư mục của file đó. Include tuyệt đối và `~/` được đi theo ở bất cứ đâu trên máy này; đường dẫn mạng và URL không được đọc. Include được đi sâu tối đa năm cấp. `globinclude`, `envinclude`, `geninclude`, include có biến bên trong và `XDG_CONFIG_DIRS` không được đi theo.
- Từ Warp: ảnh nền, và gradient, vốn chỉ lấy được màu đầu tiên (gradient viết trên một dòng thì bị bỏ qua). Theme nằm sau 200 theme đầu của một thư mục, hoặc sâu quá ba cấp thư mục, không được liệt kê; theme trong thư mục chỉ được link vào thư mục theme cũng vậy.
- Việc nhập bị từ chối khi mục `terminal` trong settings, hoặc một bảng màu đã lưu trong đó, không đọc được. Thông báo cho biết chỗ nào; sửa xong rồi nhập lại.

## Cuộn

Duyệt lịch sử terminal bằng các phím tắt sau:

| Thao tác             | macOS                            | Linux/Windows    |
| -------------------- | -------------------------------- | ---------------- |
| Cuộn lên một trang   | `Shift+PageUp` hoặc `Cmd+Up`     | `Shift+PageUp`   |
| Cuộn xuống một trang | `Shift+PageDown` hoặc `Cmd+Down` | `Shift+PageDown` |
| Cuộn lên một dòng    | `Shift+Up`                       | `Shift+Up`       |
| Cuộn xuống một dòng  | `Shift+Down`                     | `Shift+Down`     |
| Cuộn lên đầu         | `Shift+Home` hoặc `Cmd+Home`     | `Shift+Home`     |
| Cuộn xuống cuối      | `Shift+End` hoặc `Cmd+End`       | `Shift+End`      |

Khi bạn đang cuộn lên trong lịch sử, một nút tròn nhỏ có mũi tên xuống hiện ở góc dưới bên phải terminal. Bấm vào để nhảy xuống cuối và focus terminal; tooltip của nó hiển thị phím tắt `terminal::ScrollToBottom` hiện tại của bạn.

Chỉnh tốc độ cuộn bằng:

```json [settings]
{
  "terminal": {
    "scroll_multiplier": 3.0
  }
}
```

## Sao chép và dán

| Thao tác | macOS   | Linux/Windows  |
| -------- | ------- | -------------- |
| Sao chép | `Cmd+C` | `Ctrl+Shift+C` |
| Dán      | `Cmd+V` | `Ctrl+Shift+V` |

### Sao chép khi chọn

Tự động sao chép văn bản đã chọn vào clipboard:

```json [settings]
{
  "terminal": {
    "copy_on_select": true
  }
}
```

### Giữ vùng chọn sau khi sao chép

Theo mặc định, văn bản vẫn được chọn sau khi sao chép. Để bỏ vùng chọn:

```json [settings]
{
  "terminal": {
    "keep_selection_on_copy": false
  }
}
```

### Gửi đoạn đang chọn cho agent {#send-a-selection-to-an-agent}

Chọn chữ trong terminal hoặc trình soạn thảo, bấm chuột phải rồi chọn **Send Selection to Agent**, hoặc chạy `agent: send selection to agent` từ bảng lệnh. Zode đặt đoạn đó vào ô nhập của agent đang chạy trong dự án, kèm tên file và số dòng, rồi mở tab của agent. Chưa có gì được gửi cho tới khi bạn nhấn Enter, nên cứ viết thêm việc bạn muốn nó làm.

Khi có nhiều agent đang chạy, đoạn chữ vào agent bạn đang nhìn thấy. Lệnh này chưa có phím tắt; bạn tự gán trong [keymap](./key-bindings.md).

## Tìm kiếm

Tìm nội dung terminal bằng `Cmd+F` (macOS) hoặc `Ctrl+Shift+F` (Linux/Windows). Thao tác này mở cùng thanh tìm kiếm dùng trong trình soạn thảo.

## Chế độ Vi

Bật/tắt điều hướng kiểu vi trong terminal bằng `Ctrl+Shift+Space`. Nhờ đó bạn điều hướng và chọn văn bản bằng phím tắt vi.

## Xoá terminal

Xoá màn hình terminal:

- macOS: `Cmd+K`
- Linux/Windows: `Ctrl+Shift+L`

## Đặt lại terminal

Chương trình dừng mà không dọn dẹp có thể để terminal bị kẹt: chuột gõ ra mã lạ, dán thì dính thêm dấu `~`, màn hình nằm mãi ở màn riêng của chương trình, hoặc `Ctrl+C` in ra chữ thay vì ngắt. Bấm chuột phải vào terminal rồi chọn **Reset Terminal**, hoặc chạy `terminal: reset terminal` từ bảng lệnh.

Thao tác này tắt báo chuột và báo focus, chế độ dán có đánh dấu (bracketed paste), màn hình phụ và các chế độ bàn phím mà chương trình đã xin. Chương trình vẫn chạy, lịch sử cuộn còn nguyên. Chương trình nào đang vẽ dở có thể cần bạn bảo nó vẽ lại, thường là `Ctrl+L`.

Với [terminal vẫn chạy tiếp](#terminals-that-keep-running), thoát Zode rồi mở lại thì terminal vẫn ở trạng thái đã đặt lại. Nếu tiến trình đang chạy nó do một bản Zode cũ chưa biết ghi lại thao tác này khởi động, tab mở ra sẽ lại kẹt như trước, và bạn đặt lại lần nữa.

## Giao thức bàn phím

Zode hỗ trợ [giao thức bàn phím của kitty](https://sw.kovidgoyal.net/kitty/keyboard-protocol/). Chương trình nào xin dùng sẽ phân biệt được những phím vốn trông giống nhau, như `Shift+Enter` với `Enter`, `Ctrl+I` với `Tab`, và nếu nó xin thì biết cả lúc phím được giữ hay thả. Bạn không phải thiết lập gì. Chương trình không xin thì nhận phím y như trước.

- Phím mà Zode dùng làm phím tắt, gồm mọi tổ hợp có `Cmd` hoặc phím Windows, vẫn thuộc về Zode.
- Phím ở bàn phím số được báo giống phím tương ứng ở bàn phím chính.
- Bấm riêng `Shift`, `Ctrl` hoặc `Alt` thì không được báo.
- Với ký hiệu cần Shift như `!`, chương trình nhận chính ký hiệu đó chứ không phải phím chứa nó.
- Phím tắt trong keymap gửi chữ cố định (`terminal::SendText`) vẫn gửi đúng chữ đã ghi.

## Option làm Meta (macOS)

Với người dùng Emacs hoặc ứng dụng dùng tổ hợp phím Meta, hãy bật Option as Meta:

```json [settings]
{
  "terminal": {
    "option_as_meta": true
  }
}
```

Cài đặt này hiểu phím Option là Meta, để các chuỗi như `Alt+X` hoạt động đúng.

## Chế độ cuộn thay thế

Khi bật, sự kiện cuộn chuột được chuyển thành phím mũi tên trong các ứng dụng như `vim` hoặc `less`:

```json [settings]
{
  "terminal": {
    "alternate_scroll": "on"
  }
}
```

## Siêu liên kết đường dẫn

Zode nhận diện đường dẫn file trong đầu ra của terminal và biến chúng thành liên kết bấm được. `Cmd+Click` (macOS) hoặc `Ctrl+Click` (Linux/Windows) mở file trong Zode, nhảy tới số dòng nếu phát hiện được.

Các định dạng thường gặp được nhận diện:

- `src/main.rs:42` — Mở tại dòng 42
- `src/main.rs:42:10` — Mở tại dòng 42, cột 10
- `File "script.py", line 10` — Traceback của Python

## Ảnh trong terminal

Chương trình có thể in ảnh thẳng vào terminal, và Zode vẽ ảnh ngay tại chỗ, xen giữa các dòng chữ. Zode hiểu ba giao thức:

- **Ảnh inline của iTerm2** — `imgcat photo.png`
- **Sixel** — `img2sixel photo.png`, `chafa -f sixel photo.png`
- **Kitty graphics** — `kitten icat photo.png`, `chafa -f kitty photo.png`

Ảnh chiếm trọn các ô, cuộn theo phần chữ xung quanh và có kích thước tính bằng ô, nên to nhỏ theo cỡ chữ của terminal. Chữ in đè lên một phần ảnh sẽ lấy lại các ô đó. Terminal trên máy bạn và terminal chạy ở máy khác đều hiện ảnh như nhau.

Những gì được vẽ:

- File PNG, JPEG, GIF (khung hình đầu), BMP và WebP tĩnh, cùng dữ liệu điểm ảnh thô mà Sixel và Kitty gửi.
- Mỗi ảnh tối đa 8 megapixel, không cạnh nào dài quá 8.192 điểm ảnh, gửi trong tối đa 8 MiB. Các phần của iTerm2 (`MultipartFile`, `FilePart`, `FileEnd`) gộp lại cũng chịu cùng giới hạn đó.
- Một ảnh chiếm tối đa 1.024 dòng. Các ảnh trong cùng một đợt output làm terminal cuộn tối đa 4.096 dòng; những ảnh sau đó bị bỏ qua.
- Các ảnh trong cùng một đợt output phủ tối đa khoảng một triệu ô (1.048.576), mỗi ảnh tính nhiều nhất một màn hình; những ảnh sau đó bị bỏ qua. Ảnh đặt mà không di chuyển con trỏ không phủ nhiều dòng hơn số dòng màn hình có.
- Ảnh bị xoá hoặc thay ngay trong đợt output đã đặt nó thì không được vẽ. Chữ ở đó vẫn còn, trừ một ô bị để trống.
- Mỗi terminal giữ tối đa 32 MB ảnh đã giải mã và 1.024 ảnh. Vượt mức đó thì ảnh cũ nhất bị bỏ, chỗ của nó để trống.

Những gì chưa hỗ trợ: file WebP động, file WebP lossless có bảng mã khiến bộ giải mã tốn hơn 32 MB (các trình mã hoá đã thử không cái nào ghi ra file như vậy), ảnh Kitty gửi bằng tên file hoặc qua bộ nhớ dùng chung (hãy dùng `kitten icat --transfer-mode=stream`), và ảnh động. Unicode placeholder của Kitty không được hỗ trợ: chương trình xin hiện ảnh qua chúng sẽ nhận trả lời lỗi, để nó in chữ thay vào. Chương trình hỏi terminal hỗ trợ gì sẽ được báo là có Sixel.

Một số agent dựa vào tên terminal để quyết định có in ảnh không, và không biết tên của Zode. Khi ảnh đang bật, chương trình được khởi chạy với `CLAUDE_CODE_FORCE_TERMINAL_IMAGES=1` cho Claude Code, trừ khi bạn hoặc môi trường của bạn đã đặt biến này. Chương trình ở máy khác không thừa hưởng môi trường của Zode, nên nó nhận giá trị mà chính Zode được khởi chạy cùng, nếu có.

Vài điều nên biết:

- Ảnh cao hơn màn hình của một chương trình toàn màn hình thì hiện các hàng cuối; những hàng đã cuộn khỏi mép trên mất luôn, giống như chữ.
- Khi chương trình chỉ cho cuộn trong một phần màn hình, ảnh cao hơn phần đó chỉ hiện các hàng nằm vừa trong nó. Chương trình đặt giới hạn đó, vẽ ảnh rồi bỏ giới hạn trong cùng một lần ghi thì ảnh vẫn có thể đè lên các dòng nằm ngoài.
- Chữ mà chương trình ghi đè lên ảnh trong cùng một đợt đầu ra với ảnh sẽ bị ảnh che. Chữ ghi sau đó thì lấy lại các ô, như đã nói ở trên.
- Terminal chạy ở máy khác tính kích thước ảnh theo ô của cửa sổ bạn đang nhìn. Khi nó mở ở hai nơi với cỡ chữ khác nhau, các dòng sau ảnh có thể lệch nhau một hai hàng giữa hai nơi.
- Ảnh đã có sẵn trên màn hình lúc bạn mở lại hoặc tham gia một terminal như vậy sẽ để trống; ảnh in ra từ lúc đó thì được vẽ.
- Trên Windows, màn hình của terminal trên máy bạn còn được chính Windows giữ, và Windows không biết ảnh đã chiếm các hàng. Đổi cỡ terminal khiến Windows vẽ lại màn hình đó, và các ảnh trên đó biến mất. Những dòng chương trình in ngay sau ảnh cũng có thể nằm dưới nó.
- Chương trình dội quá nhiều ảnh vào terminal, hoặc gửi một ảnh giải mã chậm, sẽ bị bỏ qua các ảnh kế tiếp trong chốc lát, để việc giải mã không làm đứng terminal. Terminal trên máy bạn cũng vậy, nên video phát bằng một chuỗi ảnh sẽ mất khung hình.

Tắt đi nếu bạn muốn terminal bỏ qua các chuỗi này như trước:

```json [settings]
{
  "terminal": {
    "inline_images": false
  }
}
```

## Đoán trước chữ gõ

Khi kết nối chậm, chẳng hạn `ssh` tới một máy ở xa, mỗi phím bạn gõ chỉ hiện ra sau khi đã đi tới máy kia rồi quay về. Bật đoán trước chữ gõ thì Zode vẽ ngay thứ bạn gõ, và đánh dấu nó cho tới khi phản hồi thật về tới.

```json [settings]
{
  "terminal": {
    "predictive_echo": "auto"
  }
}
```

- `"off"` — không vẽ trước gì cả (mặc định)
- `"auto"` — chỉ vẽ trước khi đo được phản hồi chậm (trung bình khoảng 30 ms, hoặc một lần phản hồi mất 50 ms), và ngừng khi phản hồi về trong vòng 30 ms vài lần liên tiếp
- `"always"` — vẽ trước ở mọi terminal, nhanh hay chậm

Zode vẽ trước ký tự ASCII in được, `Backspace` và hai phím mũi tên trái, phải. Ký tự còn là phỏng đoán được gạch chân; `predictive_echo_style` đổi kiểu đánh dấu sang `"dim"` (làm mờ) hoặc `"none"` (không đánh dấu).

Zode chỉ vẽ trước phần bạn gõ. Những gì đứng sau nó trên dòng, như gợi ý của shell hay phần còn lại của dòng bạn đang sửa ở giữa, được để cho shell vẽ lại, nên có thể lệch một ký tự trong chốc lát.

Zode chỉ vẽ trước trên dòng mà máy kia đã cho thấy nó phản hồi chữ bạn gõ. Chờ lâu không được tính là bằng chứng:

- Trên mỗi dòng, chữ cái hoặc chữ số đầu tiên bạn gõ không được vẽ trước. Zode bắt đầu vẽ khi nó đã quay về, nên dấu nhắc mật khẩu đã hiện trên màn hình, vốn không phản hồi gì hoặc chỉ phản hồi ký tự che như `*`, vẫn trống. Sau khi gõ nhanh có thể phải thêm vài chữ nữa, nếu dòng mới bắt đầu bằng đúng những chữ của dòng trước.
- Dòng bạn bắt đầu gõ trên một hàng trống, không có gì bên trái con trỏ, không được vẽ trước: đó là chỗ bạn đứng khi một lệnh còn đang khởi động, và khi chương trình đọc mà không có dấu nhắc (`cat`). Dấu nhắc có hiện ra sau phím đầu tiên của bạn thì dòng đó vẫn không được vẽ trước.
- Dòng bạn bắt đầu gõ ngay sau khi dấu nhắc hiện ra không được vẽ trước, phần của một lệnh dài tràn xuống hàng kế tiếp cũng vậy.
- Sau `Tab`, mũi tên lên hoặc xuống, một phím `Ctrl`, một lần dán, hoặc một phím gõ lúc đang cuộn ngược, phần còn lại của dòng đó không được vẽ trước: thứ máy kia in ra tiếp theo không phải là phản hồi cho chữ bạn gõ. Zode vẽ lại từ dòng kế tiếp, hoặc chậm thêm một dòng nếu bạn nhấn `Enter` trước khi thấy kết quả hoặc phím đó không đưa gì vào chỗ con trỏ (`Ctrl-C`, `Tab` chỉ liệt kê hoặc kêu bíp).
- Trong terminal mới, và ngay sau khi bạn bật cài đặt này, một hai dòng đầu không được vẽ trước.
- Không vẽ trong chương trình toàn màn hình (`vim`, `htop`), khi bạn đang cuộn ngược lịch sử, hay trên dòng có ký tự rộng như chữ CJK hoặc emoji.
- Không vẽ gì cạnh phần chữ mà chương trình yêu cầu giấu đi.
- Phỏng đoán sai, hoặc không có phản hồi sau vài giây, sẽ bị gỡ khỏi màn hình và đầu ra thật được hiện.
- `Enter` cũng gỡ các phỏng đoán: dòng hiện lại khi máy kia phản hồi.

Những gì chưa chặn được: Zode không thể biết một chương trình sắp ngừng phản hồi. Ký tự bạn gõ trước dấu nhắc mật khẩu, khi nó chưa hiện trên màn hình, có thể hiện ra trong chốc lát ở các trường hợp sau:

- chương trình ngừng phản hồi giữa dòng mà không in gì ra trước;
- một câu hỏi trả lời bằng một phím được nối ngay bằng dấu nhắc mật khẩu (`Continue? y`, rồi tới mật khẩu);
- chương trình in chữ không xuống dòng, như `Connecting `, rồi hỏi mật khẩu ngay trên hàng đó;
- một chương trình khác in ra đúng chữ bạn vừa gõ ở dấu nhắc mật khẩu.

Ký tự như vậy chỉ hiện trong lúc chờ phản hồi: nó biến mất khi chương trình in ra thứ không khớp, và muộn nhất sau ba giây. Nếu bạn hay gõ mật khẩu trước khi dấu nhắc hiện ra, hãy chờ dấu nhắc hoặc để tính năng đoán trước ở chế độ tắt.

## Cấu hình bảng

### Vị trí dock

```json [settings]
{
  "terminal": {
    "dock": "bottom"
  }
}
```

Tuỳ chọn: `"bottom"` (mặc định), `"left"`, `"right"`

### Kích thước mặc định

```json [settings]
{
  "terminal": {
    "default_width": 640,
    "default_height": 320
  }
}
```

Khi terminal được gắn ở dưới, `default_height` đặt chiều cao của cả dock dưới, không chỉ của terminal — dock giữ một chiều cao chung cho mọi bảng gắn ở đó. Chuyển sang bảng debug không làm đổi cạnh; kéo khi bảng debug đang hoạt động cũng đổi cỡ terminal.

### Nút terminal

Ẩn nút terminal trên thanh trạng thái:

```json [settings]
{
  "terminal": {
    "button": false
  }
}
```

### Thanh công cụ

Hiện tiêu đề terminal trong thanh công cụ breadcrumb:

```json [settings]
{
  "terminal": {
    "toolbar": {
      "breadcrumbs": true
    }
  }
}
```

Shell của bạn có thể đặt tiêu đề bằng chuỗi escape `\e]2;Title\007`.

## Lệnh nhanh

Nút lệnh trên thanh công cụ của bảng terminal liệt kê những lệnh bạn hay chạy. Chọn một mục thì lệnh được gõ vào terminal đang ở phía trước. Rê chuột lên mục để xem nó sẽ gõ gì.

**Add Quick Command…** ở cuối menu hỏi tên và lệnh, rồi ghi vào cài đặt của bạn. Bạn cũng có thể tự viết:

```json [settings]
{
  "terminal": {
    "quick_commands": [
      { "label": "Run tests", "command": "cargo test" },
      { "label": "Log", "command": "git log --oneline -20", "submit": false },
      {
        "label": "Review",
        "command": "Review the diff and list what could break",
        "agent_prompt": true
      }
    ]
  }
}
```

- Lệnh được nhấn Enter giúp bạn, trừ khi ghi `"submit": false`.
- Với `"agent_prompt": true`, đoạn chữ vào ô nhập của agent đang chạy trong dự án chứ không vào terminal. Zode không bao giờ tự gửi: bạn đọc lại rồi nhấn Enter.

### Lệnh của dự án

Dự án có thể liệt kê lệnh riêng trong `.zode/settings.json`, cùng khoá `terminal.quick_commands`. Người viết dự án là người chọn các lệnh đó, nên:

- Chúng chỉ hiện sau khi bạn [tin cậy dự án](./worktree-trust.md).
- Menu xếp chúng riêng, dưới mục **From This Project**.
- Chúng chỉ được gõ ra. Zode không bao giờ nhấn Enter cho chúng, dù `submit` ghi gì, nên hãy đọc lệnh trước. Ở terminal sẽ chạy từng dòng ngay khi dán, nhiều dòng được gõ gộp thành một. Dấu tab trong lệnh được gõ thành dấu cách, vì shell có thể chạy một phần dòng lệnh khi gặp `Tab`.

Zode chỉ đọc file cài đặt ở gốc mỗi thư mục, và lấy tối đa 50 lệnh từ đó.

## Tích hợp với task

Terminal tích hợp với [hệ thống task](./tasks.md) của Zode. Khi bạn chạy một task, nó thực thi trong terminal. Chạy lại task cuối từ terminal bằng:

- macOS: `Cmd+Alt+R`
- Linux/Windows: `Ctrl+Shift+R` hoặc `Alt+T`

## Gửi văn bản và phím bấm

Để tuỳ chỉnh phím tắt nâng cao, bạn có thể gửi văn bản thô hoặc phím bấm tới terminal:

```json [keymap]
{
  "context": "Terminal",
  "bindings": {
    "alt-left": ["terminal::SendText", "\u001bb"],
    "ctrl-c": ["terminal::SendKeystroke", "ctrl-c"]
  }
}
```

## Tất cả cài đặt terminal

Danh sách đầy đủ cài đặt terminal xem ở [mục Terminal trong Tất cả cài đặt](./reference/all-settings.md#terminal).

## Tiếp theo

- [Task](./tasks.md) — Chạy lệnh và script từ Zode
- [REPL](./repl.md) — Thực thi code tương tác
- [Tham chiếu CLI](./reference/cli.md) — Giao diện dòng lệnh để mở file trong Zode
