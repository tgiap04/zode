---
title: Run on Another Machine - Zode
description: Keep your code on this machine and run its builds, tests, terminals, language servers and dev servers on another Zode of your account.
---

# Chạy trên máy khác

Project của bạn nằm ở máy này (gọi là **A**): bạn sửa code ở đây, còn git,
agent và các thay đổi chưa lưu không bao giờ rời khỏi máy. Một Zode khác trong
tài khoản của bạn (**B**) chạy những thứ bạn chọn: task, terminal, language
server và các server mà app của bạn khởi động. Zode giữ một bản sao các file
của project trên B để chúng làm việc.

Đây là chiều ngược lại của [phát triển từ xa](./remote-development.md), nơi
code nằm ở máy kia. Dùng tính năng này khi B nhanh hơn, chạy hệ điều
hành khác (build cho Windows từ một máy Mac), hoặc có phần cứng hay
mạng mà bản build cần.

- [Trước khi bắt đầu](#before-you-start)
- [Chạy task trên B](#run-a-task-on-b)
- [Mở terminal trên B](#open-a-terminal-on-b)
- [Chạy language server trên B](#run-a-language-server-on-b)
- [Mở dev server đang chạy trên B](#open-a-dev-server-running-on-b)
- [Debug chương trình chạy trên B](#debug-a-program-running-on-b)
- [Những gì được sao chép](#what-is-copied)
- [Trạng thái và lỗi](#status-and-errors)
- [Đo kết nối](#measure-the-connection)
- [Ghép đôi cho phép gì](#what-pairing-allows)
- [Giới hạn](#limits)

## Trước khi bắt đầu

1. Đăng nhập cùng một tài khoản Zode trên cả hai máy.
2. Trên B, bật [Điều khiển từ xa](./remote-control.md#turn-it-on).
3. Trên A, ghép đôi với B: bấm nút tài khoản ở cuối thanh rail, chọn
   **Open a Zode on Your Account…**, rồi **Pair…** cạnh B, và xác nhận sáu chữ
   số trên cả hai máy.
4. Hai máy phải chạy cùng một phiên bản Zode.

Hai máy nói chuyện qua relay zodekit.com, mã hoá đầu cuối, nên
không cần chung mạng hay SSH tới được nhau. Một Zode đã ghép đôi
vốn đã mở được mọi thư mục và terminal trên B, nên chạy thứ gì đó ở đó không
cần thêm quyền nào.

## Chạy task trên B

Cách nhanh nhất không cần sửa setting: mở danh sách task (**Spawn Task**, hoặc
`task: spawn` trong command palette), chọn B ở menu **Run on** dưới cùng, rồi
chọn task. Menu liệt kê các Zode bạn đã ghép đôi, cùng **This Machine** và
**As Set in the Task** (mặc định). Zode giữ lựa chọn này cho các task chạy sau
cho tới khi bạn thoát, và hiện nó trên menu.

Muốn một task luôn chạy trên B thì thêm `executor` cho task: tên của B trong
tài khoản của bạn.

```json [tasks]
[
  {
    "label": "build",
    "command": "cargo build",
    "executor": "my-windows-pc"
  }
]
```

Khi bạn chạy, Zode kết nối tới B, sao chép mọi file bạn đã lưu kể từ lần chạy
trước, rồi mới khởi động task ở đó, nên bản build luôn thấy đúng những gì bạn
đã lưu. Các đường dẫn trong lệnh, đối số, biến môi trường và thư mục làm việc
trỏ vào project được đổi sang bản sao trên B. Task chạy với môi trường của
chính B (`PATH` và toolchain của nó); biến môi trường của máy này không được
gửi đi.

`"executor": "local"`, hoặc không có `executor`, chạy task ở đây như trước.

Đường dẫn B in ra, chẳng hạn lỗi biên dịch, mở đúng file ở đây khi bạn
Cmd-click (Ctrl-click trên Linux và Windows).

## Mở terminal trên B

Trong terminal panel, bấm **+** và chọn **New Terminal on _tên_**, hoặc bấm
chuột phải trong terminal rồi chọn ở đó. Terminal mở trong bản sao của project
trên B. Danh sách là các Zode bạn đã ghép đôi; nó được đọc lại mỗi lần mở menu
và hiện ra ngay khi có kết quả.

## Chạy language server trên B

Đặt `executor` trong setting của server. Khi đó server chạy trên B với bản sao,
và editor ở đây dùng nó như một server local: hover, completion, go to
definition, đổi tên, diagnostics.

```json [settings]
{
  "lsp": {
    "rust-analyzer": {
      "executor": "my-windows-pc"
    }
  }
}
```

Server không được tìm ở máy này, nên chỉ cần cài nó trên B. Zode chạy
tên của server như một lệnh ở đó; khi lệnh khác tên hoặc
không nằm trong `PATH` của B, hãy đặt nó, đọc như một đường dẫn trên B:

```json [settings]
{
  "lsp": {
    "rust-analyzer": {
      "executor": "my-windows-pc",
      "binary": {
        "path": "C:\\Users\\me\\.cargo\\bin\\rust-analyzer.exe",
        "arguments": []
      }
    }
  }
}
```

Khi câu trả lời trỏ tới một file chỉ có trên B, chẳng hạn mã nguồn của một thư
viện, Zode sao file đó về đây để mở được. Thay đổi bạn làm trên bản sao đó chỉ
nằm ở đây.

## Mở dev server đang chạy trên B

Cmd-click (Ctrl-click trên Linux và Windows) một link `localhost`, `127.0.0.1`
hoặc `[::1]` mà terminal trên B in ra, chẳng hạn `http://localhost:5173`. Zode
forward cổng đó của B về máy này và mở trang, trong
[trình duyệt trong IDE](./browser.md) trừ khi bạn đặt link mở bằng trình duyệt
mặc định. Nó dùng cùng số cổng ở đây khi cổng còn trống, nếu không thì một
cổng khác. Cổng được forward giữ tới khi ngắt kết nối với B.

Cổng forward chỉ nghe trên loopback của máy này, và B chỉ nối tới loopback của
chính nó, nên không gì khác trên mạng của hai bên dùng được chúng.

## Debug chương trình chạy trên B

Khởi động debug adapter trên B ở chế độ server bằng một task có
`executor`, rồi forward cổng của nó bằng action `execution_host::ForwardPort`,
ví dụ từ một phím tắt:

```json [keymap]
[
  {
    "bindings": {
      "cmd-alt-p": [
        "execution_host::ForwardPort",
        { "host": "my-windows-pc", "port": 9229 }
      ]
    }
  }
]
```

Sau đó kết nối tới nó bằng `tcp_connection` trong cấu hình debug, và cho
adapter biết đường dẫn trên B ứng với máy này thế nào bằng setting riêng của nó
(`pathMappings`, `sourceMap` hoặc `localRoot`/`remoteRoot`, tuỳ
adapter):

```json [debug]
[
  {
    "label": "Attach to the app on B",
    "adapter": "JavaScript",
    "request": "attach",
    "tcp_connection": { "host": "127.0.0.1", "port": 9229 },
    "localRoot": "$ZODE_WORKTREE_ROOT",
    "remoteRoot": "C:\\Users\\me\\AppData\\Local\\Zode\\execution-mirrors\\<id>"
  }
]
```

Thư mục bản sao trên B hiện ở thư mục làm việc của bất kỳ terminal nào bạn mở
trên B.

## Những gì được sao chép

- Mọi file của project mà git không ignore, giữ nguyên từng byte, kể cả kiểu
  xuống dòng.
- Không sao chép: file bị ignore (`target/`, `node_modules/`, đầu ra build), thư
  mục `.git`, symbolic link, và file lớn hơn 64 MiB. Hãy cài phụ thuộc trên
  chính B, ví dụ bằng một task.
- Cũng không sao chép: file khớp setting `private_files` của bạn, mặc định gồm
  file `.env*`, khoá và chứng chỉ. Quy tắc này áp dụng cả khi git không ignore
  chúng, nên bí mật không tự rời khỏi máy này. Nếu bản build trên B cần một
  file như vậy, hãy tự đặt nó vào thư mục bản sao trên B (thư mục này hiện ở
  thư mục làm việc của terminal trên B). Zode chỉ xoá file do chính nó sao
  chép, nên file đó được giữ lại.
- Cũng bị bỏ qua: file có tên mà Windows không giữ nguyên được, như `con.txt`,
  `aux.rs`, `COM1`, tên kết thúc bằng dấu chấm hoặc dấu cách, hay chứa
  `< > " | ? * : \`. Bản sao giống hệt nhau trên mọi máy, nên quy tắc này áp
  dụng dù B chạy hệ điều hành nào. Phần còn lại vẫn được sao chép, lần đồng bộ
  không lỗi, và log (`zode: open log` trong command palette) ghi tên từng file
  bị bỏ qua cùng lý do. Đổi tên file để nó được sao chép.

File đã được sao chép nhưng sau đó không sao chép được nữa, vì đã vượt
giới hạn hoặc không đọc được, sẽ bị xoá khỏi bản sao, để bản build trên B
không bao giờ dùng nhầm phiên bản cũ.

Bản sao nằm trên B trong thư mục dữ liệu của Zode, dưới `execution-mirrors`
(`%LOCALAPPDATA%\Zode\execution-mirrors` trên Windows), mỗi project một thư
mục. Zode chỉ ghi hoặc xoá ở đó, và chỉ xoá những file do chính nó sao chép:
những gì bản build tạo ra trong bản sao được giữ lại. Bản sao vẫn còn sau khi
ngắt kết nối, nên lần kết nối sau chỉ gửi phần đã đổi; xoá thư mục của nó để
gỡ bản sao.

## Trạng thái và lỗi

Khi project đang dùng B, status bar hiện tên B, và tiến độ sao chép
(`syncing 120/5000`) trong lúc đang chạy. Nếu sao chép lỗi, nó báo lỗi, kèm lý
do trong tooltip.

Nếu không dùng được B khi bạn chạy task (offline, chưa ghép đôi, sai tên),
Zode báo lý do và đưa ra **Run on This Machine**, chạy task đó ở đây
một lần. Nó không bao giờ tự rơi về máy này, vì kết quả có
thể khác.

Kết nối tới B đóng sau mười phút kể từ khi terminal, task hoặc language server
cuối cùng trên đó kết thúc.

## Đo kết nối

Để kiểm kết nối tới B có đủ nhanh không, mở một project trên B bằng
**Open a Project on**, rồi chạy `execution host: measure connection` từ command
palette trong cửa sổ đó. Lệnh báo độ trễ hỏi-đáp, thời gian một file vừa lưu
tới được B, tốc độ truyền và ước lượng lần sao chép đầu của một project 200 MB,
rồi chép kết quả vào clipboard.

## Ghép đôi cho phép gì

Ghép đôi hai máy là trao cho Zode kia quyền ngang một shell trên B, giống như
một terminal trên B: nó chạy được mọi lệnh ở đó, đọc được mọi file mà user của
bạn trên B đọc được, và nối được tới mọi cổng trên loopback của B. Zode không thu
hẹp quyền này vào bản sao của project, nên chỉ ghép đôi máy bạn tin và bỏ ghép
máy không còn dùng. Tài khoản khác hay thiết bị khác không vào được B theo cách này.

Zode vẫn chặn một phiên dồn quá nhiều lên B: tối đa 64 tiến trình và kết nối
cùng lúc, và không quá 16 MiB đầu vào chờ một tiến trình đã ngừng đọc. Mọi thứ
phiên đã khởi động trên B bị kết thúc khi kết nối đóng. B cũng chỉ mở tối đa 64
bản sao project kể từ lúc Zode khởi động ở đó, bất kể kết nối nào yêu cầu; hãy
khởi động lại Zode trên B để mở thêm.

## Giới hạn

- Mỗi project chạy thứ gì đó trên B dùng một trong bốn kết nối của B.
- Dữ liệu qua relay tính vào gói của bạn: gói Free là 5 GiB mỗi
  ngày. Lần sao chép đầu của project lớn tốn nhiều nhất; các lần sau chỉ gửi
  phần đã đổi.
- Language server trả lời chậm hơn local, đúng bằng một vòng hỏi-đáp tới B.
- Language server không được tự tải về B.
- Quyền đọc, ghi và thực thi được sao từ máy Mac hoặc Linux sang máy có dùng
  chúng; máy Windows không có quyền nào để gửi, nên script sao từ đó phải
  `chmod +x` trên B.
- Debug adapter chỉ chạy trên B theo cách ở
  [Debug chương trình chạy trên B](#debug-a-program-running-on-b).
