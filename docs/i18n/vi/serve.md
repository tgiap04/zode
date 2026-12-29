---
title: Zode không cần màn hình
description: Chạy Zode trên máy chủ hoặc qua SSH với --serve, rồi điều khiển dự án, agent và terminal của nó từ điện thoại, trình duyệt hoặc Zode khác đã ghép nối.
---

# Zode không cần màn hình

`--serve` chạy Zode trên một máy không có ai ngồi trước, như máy chủ Linux hoặc
máy Mac bạn vào qua SSH. Zode không mở cửa sổ nào và không cần màn hình. Bạn làm
việc với dự án, agent và terminal của nó từ thiết bị đã ghép nối, giống hệt như
với một Zode đang mở: xem [Điều khiển từ xa](./remote-control.md).

Zode chỉ chạy kiểu này khi bạn tự khởi động, và không mở cổng mạng nào. Thiết bị
đến được máy qua relay mã hoá như với mọi Zode khác, ngoài ra không còn đường nào.

Tính năng này có trên Linux và macOS, chưa có trên Windows.

## Khởi động {#start-it}

Bạn cần có [lệnh `zode`](./reference/cli.md#installation). Gõ kèm các thư mục cần
mở:

```sh
zode --serve ~/projects/website ~/projects/api
```

Nếu chưa cài lệnh `zode`, hãy gọi thẳng ứng dụng với cùng các tuỳ chọn đó:
`~/.local/zode.app/libexec/zode-editor` trên Linux, hoặc
`/Applications/Zode.app/Contents/MacOS/zode` trên macOS.

Các dự án mở ở lần trước cũng được mở lại, theo cài đặt
`restore_on_startup`. Điện thoại đã ghép nối có thể mở thêm.

Zode không khởi động nếu đã có một Zode khác chạy cùng thư mục dữ liệu. Hãy thoát
Zode kia, hoặc cho Zode này một thư mục riêng bằng `--user-data-dir <thư mục>`.

Trên Linux, nếu Zode không chạy được, lệnh này liệt kê các thư viện hệ thống còn thiếu:

```sh
ldd ~/.local/zode.app/libexec/zode-editor | grep "not found"
```

## Đăng nhập và ghép nối {#sign-in-and-pair}

Lần đầu, hãy khởi động trong một terminal bạn gõ được. Những gì vốn làm
trong cửa sổ thì ở đây là một từ bạn gõ vào; `help` liệt kê tất cả.

1. Gõ `sign-in`. Zode in ra một địa chỉ và một mã. Mở địa chỉ đó trên bất kỳ
   thiết bị nào có trình duyệt, xem mã có giống không rồi chấp thuận.
2. Gõ `pair`. Zode vẽ một mã QR. Quét mã bằng ứng dụng Zode trên điện thoại. Mã
   dùng được một lần, trong hai phút; nhấn Enter để gỡ xuống.

Muốn ghép nối trình duyệt hoặc một Zode khác, hãy chọn máy này ở bên đó và bắt đầu
ghép nối. Hai bên cùng hiện sáu chữ số. Nếu giống nhau, gõ sáu chữ số đó vào
terminal. Nếu khác, gõ `no`. Trả lời sai ba lần thì việc ghép nối bị khoá cho đến
khi bạn gõ `unlock`.

| Gõ           | Để                                                                                 |
| ------------ | ---------------------------------------------------------------------------------- |
| `devices`    | Liệt kê các thiết bị đã ghép nối                                                   |
| `forget <n>` | Thôi tin cậy một thiết bị trong số đó                                              |
| `disconnect` | Ngắt mọi thiết bị đang kết nối                                                     |
| `trust`      | Liệt kê các thư mục đang ở [Chế độ hạn chế](./worktree-trust.md)                   |
| `trust <n>`  | Tin cậy thư mục mang số đó trong danh sách hiện gần nhất, để thiết bị dùng được nó |
| `retry`      | Khởi động lại điều khiển từ xa sau khi nó dừng                                     |
| `sign-out`   | Đăng xuất tài khoản                                                                |

Không ai ghép nối được nếu không có câu trả lời gõ tại terminal này. Khi Zode chạy
không có terminal, chẳng hạn như một dịch vụ, thiết bị đã ghép nối vẫn kết nối
được, còn thiết bị mới bị từ chối ngay.

`--serve` bật điều khiển từ xa trong lúc nó chạy. Cài đặt của bạn không đổi, nên
Zode bạn mở bằng cửa sổ sau này vẫn như cũ.

### Thông tin đăng nhập nằm ở đâu {#where-the-sign-in-is-kept}

Zode lưu thông tin đăng nhập và khoá ghép nối trong keychain của hệ thống. Máy chủ
thường không có keychain, còn macOS khoá keychain khi bạn vào qua SSH. Khi đó Zode
hỏi bạn có muốn lưu vào file không:
`serve/credentials.json` trong thư mục dữ liệu, chỉ người dùng của bạn đọc được.

Ai đọc được file đó, hoặc một bản sao lưu của nó, đều có thể mạo danh bạn. Trên
macOS, bạn có thể mở khoá keychain trước khi khởi động Zode để khỏi cần file này:

```sh
security unlock-keychain
```

Muốn quay lại dùng keychain, hãy xoá file, rồi đăng nhập và ghép nối lại.

## Dừng lại {#stop-it}

Nhấn Ctrl-C, hoặc gửi SIGTERM cho tiến trình. Đóng terminal cũng làm Zode dừng,
trừ khi bạn khởi động bằng `nohup`.

[Agent](./managing-agents.md#agents-that-keep-running) và
[terminal](./terminal.md#terminals-that-keep-running) được đặt là chạy tiếp sẽ
chạy tiếp, và hiện lại khi Zode chạy lại. Những cái khác kết thúc theo Zode.

## Chạy như một dịch vụ {#run-it-as-a-service}

Trước hết hãy đăng nhập và ghép nối bằng tay, dừng Zode, rồi lưu nội dung sau vào
`~/.config/systemd/user/zode.service`. Dịch vụ cần đường dẫn đầy đủ của ứng dụng:

```ini
[Unit]
Description=Zode, controlled from paired devices

[Service]
ExecStart=%h/.local/zode.app/libexec/zode-editor --serve %h/projects/website
Restart=on-failure
RestartSec=10
# Agents and terminals that keep running are left alone when Zode stops.
KillMode=process
TimeoutStopSec=30

[Install]
WantedBy=default.target
```

Khởi động dịch vụ, và cho nó chạy cả khi bạn không đăng nhập vào máy:

```sh
systemctl --user daemon-reload
systemctl --user enable --now zode
loginctl enable-linger
```

Sau này muốn ghép nối thêm thiết bị, hãy dừng dịch vụ, khởi động Zode bằng tay,
ghép nối, rồi chạy lại dịch vụ.

## Log {#logs}

Zode ghi log vào file quen thuộc: `~/.local/share/zode/logs/Zode.log` trên Linux,
`~/Library/Logs/Zode/Zode.log` trên macOS. Mã đăng nhập, mã ghép nối và token
không bị ghi vào đó. Những gì Zode in ra terminal rất ngắn, và nằm trong journal
khi chạy như dịch vụ:

```sh
journalctl --user -u zode
```

## Những điểm khác {#what-is-different}

- **Câu hỏi bị từ chối.** Những gì vốn chờ trả lời trong cửa sổ, như
  mật khẩu SSH hay chọn file, bị từ chối ngay và log có ghi
  lại. Agent chờ bạn duyệt thì không bị ảnh hưởng: bạn trả lời từ
  thiết bị đã ghép nối như mọi khi.
- **Không mở dự án trên máy khác.** Chỉ mở thư mục của chính máy
  đang chạy Zode.
- **Tắt cập nhật,** vì cài bản mới xong phải khởi động lại. Hãy cập nhật theo cách
  bạn đã cài, rồi chạy lại Zode.
- **Tắt thông báo trên màn hình,** vì không có màn hình. Thông báo đẩy tới thiết
  bị đã ghép nối vẫn hoạt động.
- **Tab trình duyệt không mở được,** vì cần cửa sổ thật. Agent không có công cụ
  trình duyệt.
- **Tiện ích mở rộng hoạt động** như trong ứng dụng.
