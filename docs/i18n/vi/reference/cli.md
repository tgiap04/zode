---
title: CLI Reference
description: "Reference for Zode's command-line interface (CLI), including opening files and directories, integrating with tools, and controlling Zode from scripts."
---

# Tham chiếu CLI

Dùng giao diện dòng lệnh (CLI) của Zode để mở file và thư mục, tích hợp với công cụ khác và điều khiển Zode từ script.

## Cài đặt {#installation}

**macOS:** Chạy lệnh `cli: install` từ bảng lệnh (command palette) ({#kb command_palette::Toggle}) để cài CLI `zode` vào `/usr/local/bin/zode`.

**Linux:** CLI được script cài đặt đặt ở `~/.local/bin/zode`. Xem [Zode trên Linux](../linux.md).

**Windows:** CLI đi kèm Zode. CLI là `zode.exe` trong thư mục `bin` của thư mục cài đặt. Nó nằm trong PATH nếu bạn đã tick tác vụ "Add to PATH" của trình cài đặt; nếu không, dùng đường dẫn đầy đủ.

## Cách dùng

```sh
zode [OPTIONS] [PATHS]...
```

## Mở file và thư mục

Mở một file:

```sh
zode myfile.txt
```

Mở một thư mục làm workspace:

```sh
zode ~/projects/myproject
```

Mở nhiều file hoặc thư mục:

```sh
zode file1.txt file2.txt ~/projects/myproject
```

Mở file tại một dòng và cột cụ thể:

```sh
zode myfile.txt:42        # Open at line 42
zode myfile.txt:42:10     # Open at line 42, column 10
```

## Tuỳ chọn

### `-w`, `--wait`

Chờ đóng hết các file đã mở rồi CLI mới thoát. Khi mở một thư mục, chờ tới khi cửa sổ đóng.

Hữu ích để tích hợp Zode với các công cụ cần trình soạn thảo chặn lại cho tới khi sửa xong (ví dụ `git commit`):

```sh
export EDITOR="zode --wait"
git commit  # Opens Zode and waits for you to close the commit message file
```

### `-n`, `--new`

Mở đường dẫn trong cửa sổ workspace mới, kể cả khi chúng đã mở trong một cửa sổ có sẵn:

```sh
zode -n ~/projects/myproject
```

### `-a`, `--add`

Thêm đường dẫn vào workspace đang focus thay vì mở cửa sổ mới. Khi có nhiều cửa sổ workspace, file mở trong cửa sổ đang focus:

```sh
zode -a newfile.txt
```

### `-r`, `--reuse`

Dùng lại một cửa sổ có sẵn, thay workspace hiện tại của nó bằng các đường dẫn mới:

```sh
zode -r ~/projects/different-project
```

### `--diff <OLD_PATH> <NEW_PATH>`

Mở giao diện diff so sánh hai file. Có thể chỉ định nhiều lần:

```sh
zode --diff file1.txt file2.txt
zode --diff old.rs new.rs --diff old2.rs new2.rs
```

### `--foreground`

Chạy Zode ở foreground, giữ terminal gắn với tiến trình. Hữu ích khi gỡ lỗi:

```sh
zode --foreground
```

### `--serve`

Chạy Zode không cửa sổ trên máy chủ hoặc qua SSH, rồi làm việc với các thư mục đã cho từ thiết bị đã ghép nối. Zode chạy ngay trong terminal này cho tới khi bạn nhấn Ctrl-C:

```sh
zode --serve ~/projects/myproject
```

Trong các tuỳ chọn khác, chỉ `--user-data-dir` và `--zode` dùng kèm được. Có trên Linux và macOS, chưa có trên Windows. Xem [Zode không cần màn hình](../serve.md).

### `--user-data-dir <DIR>`

Dùng một thư mục tuỳ chọn cho toàn bộ dữ liệu người dùng (cơ sở dữ liệu, extension, log) thay cho vị trí mặc định:

```sh
zode --user-data-dir ~/.zode-custom
```

Vị trí mặc định:

- **macOS:** `~/Library/Application Support/Zode`
- **Linux:** `$XDG_DATA_HOME/zode` (thường là `~/.local/share/zode`)
- **Windows:** `%LOCALAPPDATA%\Zode`

### `-v`, `--version`

In phiên bản Zode rồi thoát:

```sh
zode --version
```

### `--uninstall`

Gỡ cài đặt Zode và xoá mọi file liên quan (chỉ macOS và Linux):

```sh
zode --uninstall
```

### `--zode <PATH>`

Chỉ định đường dẫn tuỳ chọn tới ứng dụng hoặc binary Zode:

```sh
zode --zode /path/to/Zode.app myfile.txt
```

## Đọc từ standard input

Đọc nội dung từ stdin bằng cách truyền `-` làm đường dẫn:

```sh
echo "Hello, World!" | zode -
cat myfile.txt | zode -
ps aux | zode -
```

Lệnh này tạo một file tạm chứa nội dung stdin và mở nó trong Zode.

## Xử lý URL

CLI có thể mở các URL `zode://`, `http://` và `https://`:

```sh
zode zode://settings
zode https://github.com/zed-industries/zed
```

## Dùng Zode làm trình soạn thảo mặc định

Đặt Zode làm trình soạn thảo mặc định cho Git và các công cụ khác:

```sh
export EDITOR="zode --wait"
export VISUAL="zode --wait"
```

Thêm các dòng này vào file cấu hình shell (ví dụ `~/.bashrc`, `~/.zshrc`).

## macOS: chuyển kênh phát hành

Trên macOS, bạn có thể khởi chạy một kênh phát hành cụ thể bằng cách truyền tên kênh làm đối số đầu tiên:

```sh
zode --stable myfile.txt
zode --preview myfile.txt
zode --nightly myfile.txt
```

## Tích hợp WSL (Windows)

Trên Windows, CLI hỗ trợ mở đường dẫn từ các bản phân phối WSL. Việc này tự động xảy ra khi khởi chạy Zode từ bên trong WSL.

## Điều khiển Zode đang chạy

Lệnh `zode` còn có thể bảo Zode đang chạy liệt kê, mở và gõ vào các tab:

```sh
zode worktree list
zode worktree create fix/login --base main
zode terminal list
zode terminal open --cwd ~/project
zode terminal send 4294967297 "npm test" --enter
zode terminal read 4294967297 --lines 50
zode agent start claude --prompt "Fix the failing test"
zode agent list
zode automation run 3f2a
```

### Bật tính năng

Tính năng này tắt cho tới khi bạn cho phép trong settings của người dùng (mở bằng `zode: open settings file`), hoặc bật **Allow Control From the Command Line** trong cửa sổ Settings:

```json
{
  "cli": {
    "allow_control": true
  }
}
```

Mặc định tắt là có lý do. Nếu không, bất cứ chương trình nào chạy dưới tài khoản của bạn, kể cả agent trong một tab, đều có thể gõ vào các tab khác và trả lời thay bạn những câu agent hỏi xin phép. File settings của dự án không bật được.

Khi đang tắt, mỗi lệnh chỉ nói cách bật rồi thôi, không làm gì cả.

### Từng lệnh làm gì

| Lệnh                                                       | Việc nó làm                                                  |
| ---------------------------------------------------------- | ------------------------------------------------------------ |
| `zode worktree list [--repo PATH]`                         | Liệt kê worktree của repository chứa `PATH`                  |
| `zode worktree create <branch> [--base REF] [--repo PATH]` | Tạo worktree trên nhánh mới, từ `HEAD` nếu không có `--base` |
| `zode terminal list`                                       | Liệt kê các tab terminal, ở panel lẫn vùng soạn thảo         |
| `zode terminal open [--cwd PATH]`                          | Mở một terminal trong terminal panel                         |
| `zode terminal read <id> [--lines N]`                      | In những gì terminal đang hiện và đã cuộn qua                |
| `zode terminal send <id> <text> [--enter]`                 | Gõ chữ vào terminal; `--enter` thì bấm Enter sau đó          |
| `zode agent list`                                          | Liệt kê các tab agent và agent đang làm gì                   |
| `zode agent start <agent> [--cwd PATH] [--prompt TEXT]`    | Mở tab agent mới, nằm sau tab bạn đang xem                   |
| `zode agent send <id> <text>`                              | Đặt chữ vào ô nhập của agent để bạn đọc lại rồi gửi          |
| `zode agent read <id> [--lines N]`                         | In những gì tab của agent đang hiện                          |
| `zode automation list`                                     | Liệt kê các automation                                       |
| `zode automation run <id>`                                 | Chạy ngay một cái                                            |

`--cwd` và `--repo` mặc định là thư mục hiện tại. Terminal hay agent được mở trong dự án chứa thư mục đó (thư mục có trên máy này thì ưu tiên dự án trên máy này), nếu không có thì trong cửa sổ bạn đang dùng. Chữ bắt đầu bằng dấu gạch thì đặt `--` phía trước: `zode terminal send 7 -- -la`.

`read` trả về chữ thuần, nhiều nhất là 2.000 dòng cuối và 256 KiB, và báo khi có phần bị bỏ bớt.

Mỗi tab giữ một id suốt thời gian nó còn mở; chừng nào Zode còn chạy thì id đó không cấp cho tab khác.

`zode worktree create` chỉ tạo worktree. Nó không mở worktree đó và không chạy các task `create_worktree` của bạn.

`zode agent send` không chuyển bạn sang tab khác. Một thông báo cho biết có chữ đang chờ, kèm nút đưa bạn tới tab đó.

`zode agent start --prompt` gửi prompt ngay khi agent sẵn sàng nhận. Agent mở kiểu này vẫn hỏi xin phép trước khi làm, kể cả ở checkout bạn đã tắt việc hỏi. Vì vậy chỉ Claude Code, Codex, Gemini CLI, Qwen Code và goose được [khởi chạy kiểu này](../managing-agents.md#automations); các agent khác bị từ chối kèm lý do. Prompt bắt đầu bằng `!` được gửi sau dòng chữ `Your task:`, với mọi agent. Không có `--prompt` thì những điều này không áp dụng.

### Những gì bị từ chối

- Không lệnh nào trả lời câu agent hỏi. `zode agent send` không bao giờ bấm Enter, và từ chối khi agent đang khởi động, đang hỏi, hoặc ô nhập còn chữ gõ dở.
- `zode terminal send` không gõ vào tab agent, vào terminal đang chạy CLI của một agent, hay vào màn hình đang hiện câu hỏi có các lựa chọn đánh số.
- `zode terminal send --enter` còn từ chối khi Zode không thấy được phím Enter sẽ tới đâu, vì biết đâu ở đó có agent đang hỏi: khi không biết trong terminal đang chạy gì (trên Windows thì luôn như vậy), khi terminal thuộc dự án trên máy khác, và khi trong đó đang chạy `tmux`, `ssh`, `docker` hay thứ tương tự. Bỏ `--enter` thì chữ vẫn được gõ, còn Enter bạn tự bấm.
- `zode terminal send` chỉ gõ chữ và dấu tab. Chữ có lẫn ký tự điều khiển khác, như `Ctrl-C` hay `Escape`, sẽ bị từ chối. Dấu tab cũng bị từ chối nếu chương trình sẽ hiểu nó là phím Tab, vì shell có thể chạy luôn một lệnh nằm trong dòng đó.
- Gửi nhiều dòng cho chương trình nhận từng dòng một thì phải có `--enter`, vì dòng nào cũng sẽ chạy.
- Cùng lúc chỉ mở được nhiều nhất 32 tab từ dòng lệnh, tính chung terminal và agent. Agent mở kèm `--prompt` còn tính vào hạn mức 16 agent mà automation và các agent khác được mở.

### Đầu ra JSON

Lệnh nào cũng nhận `--json`. Các trường gồm:

| Lệnh                           | Đầu ra                                                                       |
| ------------------------------ | ---------------------------------------------------------------------------- |
| `worktree list`                | Danh sách `path`, `branch`, `head`, `is_main`, `is_missing`                  |
| `worktree create`              | `path`, `branch`                                                             |
| `terminal list`                | Danh sách `id`, `title`, `directory`, `project`                              |
| `terminal open`, `agent start` | `id`                                                                         |
| `terminal read`, `agent read`  | `id`, `text`, `truncated`                                                    |
| `terminal send`, `agent send`  | `id`, `submitted` (đã bấm Enter hay chưa)                                    |
| `agent list`                   | Danh sách `id`, `agent`, `title`, `directory`, `project`, `status`           |
| `automation list`              | Danh sách `id`, `name`, `agent`, `project`, `enabled`, `trigger`, `last_run` |
| `automation run`               | `id`, `status` (`started` hoặc `skipped_by_precheck`)                        |

`status` của agent là `starting`, `idle`, `working`, `asking`, `asleep`, `exited` hoặc `failed`. `trigger` có `on` (`schedule`, `new_issue` hoặc `new_pull_request`) kèm `cron` hoặc `repo`. `last_run` là `null`, hoặc có `at`, `status` (`started`, `missed`, `skipped_by_precheck` hoặc `failed`) và `reason` nếu thất bại. Trường không có giá trị thì là `null`.

Lệnh thất bại sẽ in lý do ra standard error và thoát với mã `1`, có `--json` hay không cũng vậy.

### Khi Zode không trả lời

Các lệnh này không bao giờ tự mở Zode. Zode phải đang chạy sẵn, và lệnh báo lỗi nếu 10 giây không nghe thấy gì. Zode cũ hơn lệnh `zode` thì không trả lời được các lệnh này; hãy cập nhật Zode. Trên macOS, không gọi được tới bản phát triển chưa đóng gói thành `Zode.app`. Trên macOS và Windows, `--user-data-dir` bị từ chối: lệnh có thể tới một Zode đang dùng thư mục dữ liệu người dùng khác.

Với dự án mở qua SSH, ghi `--cwd` và `--repo` theo đường dẫn trên máy từ xa. Terminal trong cửa sổ nổi không được liệt kê.

Chỉ từ đầu tiên mới tạo thành các lệnh này, nên tuỳ chọn phải viết sau nó, ví dụ `zode agent list --json`. File hay thư mục tên `worktree`, `terminal`, `agent` hoặc `automation` vẫn mở được bằng `zode ./agent`.

## Mã thoát

| Mã  | Ý nghĩa                     |
| --- | --------------------------- |
| `0` | Thành công                  |
| `1` | Lỗi (chi tiết in ra stderr) |

Khi dùng `--wait`, mã thoát cho biết các file đã được lưu trước khi đóng hay chưa.
