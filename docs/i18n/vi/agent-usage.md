---
title: Agent Usage Indicator
description: What the status bar shows about your coding agents' quotas and balances, the popover it opens, where each number comes from, when it is read, what is kept on disk, and when nothing is shown.
---

# Chỉ báo mức dùng agent

Một chỉ báo nhỏ ở bên trái thanh trạng thái cho biết bạn đã dùng bao nhiêu
hạn mức của từng coding agent:

```
Used  [Claude] 53%  [Codex] 10%  [Kimi] 4%
```

Mỗi agent có biểu tượng riêng. Agent chưa được thiết lập trên máy bạn thì
không chiếm chỗ nào.

**Bấm trái** vào chỉ báo để mở bảng mức dùng. **Bấm phải** để chọn những agent
nào được đọc. Các setting liên quan được liệt kê ở
[Cài đặt thanh trạng thái](./visual-customization.md#status-bar).

## Có gì thay đổi {#what-changed}

Nếu bạn đã dùng chỉ báo này từ trước:

- Zode đọc mức dùng mỗi 15 phút, không còn mỗi 60 giây.
- `agent_usage_display` giờ mặc định là `compact`.
- Đọc thêm được bảy agent: Kimi, MiniMax, Grok, ZCode, Muse, Mistral Vibe và
  DeepSeek. Agent nào cũng bật sẵn và không hiện gì cho tới khi được thiết lập.
- Nếu bạn đã ẩn mọi mục mức dùng, chỉ báo vẫn ẩn.

## Trên thanh trạng thái {#the-status-bar}

Chữ `Used` hoặc `Remaining` chỉ xuất hiện một lần, trước các agent. Nó theo
`agent_usage_percent`. Agent gần chạm giới hạn nhất đứng đầu.

`agent_usage_display` chọn mỗi agent hiện bao nhiêu thông tin:

- `compact`, mặc định: mỗi agent một phần trăm, của cửa sổ được dùng nhiều nhất.
  Cửa sổ chỉ thuộc về một model không được chọn, trừ khi agent không còn cửa sổ nào khác.
  Khi giới hạn Fable riêng của Claude được hiện, tên của nó đứng sau con số.
  Rê chuột lên một agent để xem con số là của cửa sổ nào.
- `detailed`: mọi cửa sổ còn đáng quan tâm, mỗi cái kèm đồng hồ đếm ngược tới
  lúc đặt lại và một thanh nhỏ. Cửa sổ bị chặn vì một cửa sổ dài hơn đã cạn thì được bỏ qua.
  Cửa sổ tháng hiện khi nó là cửa sổ duy nhất hoặc khi nó chặn các cửa sổ khác.
  Gemini ghi tên model, còn Antigravity ghi tên các pool.

Đồng hồ đếm ngược có dạng `47m`, `3h 54m` hoặc `6d 7h`. Số có màu xanh khi mức
đã dùng dưới 80%, màu cảnh báo từ 80% và màu lỗi từ 90%.

Trong cửa sổ hẹp, chỉ báo thu nhỏ dần: thanh và chữ trạng thái biến mất trước,
rồi mỗi agent chỉ còn một phần trăm, rồi các agent gộp vào ô `+N`, những agent
dưới 80% trước. Rê chuột lên ô đó để xem bên trong có gì.

Nút làm mới ở cuối chỉ báo đọc lại mọi agent đang hiện.

### Trong lúc chờ số liệu {#while-numbers-are-on-their-way}

Mỗi agent được vẽ ngay khi nó trả lời. Trong lần đọc đầu tiên, agent hiện
`···` (`--` với Antigravity). Tam giác cảnh báo nghĩa là một lần đọc bị lỗi,
hoặc, khi đứng sau con số, là số đã cũ. `--` nghĩa là không có gì để đọc. Vài
trạng thái được viết thành chữ, như `Updates when Claude runs`. Mở bảng mức
dùng để biết lý do.

### Định dạng riêng của bạn {#your-own-format}

`agent_usage_format` thay các con số của từng agent trên thanh trạng thái bằng
mẫu của riêng bạn. Ví dụ:

```json [settings]
{
  "status_bar": {
    "agent_usage_format": "{provider} {5h}[ ({5h.reset})]"
  }
}
```

| Ký hiệu thay thế                              | Được thay bằng                         |
| --------------------------------------------- | -------------------------------------- |
| `{provider}`, `{plan}`                        | Tên agent và tên gói                   |
| `{buckets}`                                   | Mọi cửa sổ kèm phần trăm               |
| `{5h}`, `{5h.reset}`, `{5h.resetAt}`          | Cửa sổ 5 giờ                           |
| `{7d}`, `{7d.reset}`, `{7d.resetAt}`          | Cửa sổ tuần                            |
| `{30d}`, `{30d.reset}`, `{30d.resetAt}`       | Cửa sổ tháng                           |
| `{fable}`, `{fable.reset}`, `{fable.resetAt}` | Cửa sổ Fable của Claude                |
| `{balance}`                                   | Số dư DeepSeek, nếu không thì để trống |

Phần trăm đã kèm dấu `%` và theo `agent_usage_percent`. `.reset` là đồng hồ đếm
ngược, `.resetAt` là giờ địa phương như `14:30`. Phần nằm trong `[...]` bị bỏ
khi một ký hiệu bên trong nó rỗng. Ngoặc không chứa ký hiệu nào thì giữ nguyên
như đã gõ, `{name}` không nhận ra cũng vậy. Các nhóm ngoặc không lồng nhau.

## Bảng mức dùng {#the-popover}

Bảng có một phần đầu, mỗi agent một hàng, và hai liên kết: **Usage details &
history** và **Manage Accounts…**.

Phần đầu có nút làm mới và menu **Usage options**. **View** chọn
**Detailed** hoặc **Compact**, còn **Show** chọn **Left** hoặc **Used**. Chúng ghi
vào `agent_usage_display` và `agent_usage_percent`.

Một hàng hiện agent, tên gói khi nhà cung cấp có nêu, và các cửa sổ của nó.
Ở Detailed, mỗi cửa sổ có phần trăm, một thanh và đồng hồ đếm ngược tới lúc đặt lại.
Một hàng còn có thể hiện:

- nút làm mới chỉ đọc riêng agent đó, sau một số lỗi và với các cửa sổ đã qua
  hạn hoặc đã đầy. Không phải agent nào cũng có
- nút **Sign in**, khi trang tài khoản có thẻ cho agent đó
- số dư hoặc credit
- với Claude hoặc Codex đăng nhập bằng API key: ước tính chi tiêu hôm nay,
  ví dụ `today $4.20 · 1.2M tok`. Con số lấy từ log phiên trên máy
  này, tính theo giá niêm yết của API. Đó không phải hoá đơn của bạn

Bấm vào một hàng, hoặc chọn nó bằng phím mũi tên rồi nhấn phải, để mở bảng chi
tiết của nó: mọi cửa sổ kèm lúc đặt lại, usage credit hoặc số dư, và nút chuyển
giữa **Used** và **Left**. Phím trái để quay lại, Escape để đóng.

Với Claude và Codex, bảng chi tiết còn liệt kê các
[tài khoản](./managing-agents.md#accounts) khác của bạn và mức dùng của chúng, kèm **Add another
account…**. Zode chỉ đọc chúng khi danh sách đang trên màn hình, mỗi tài khoản
nhiều nhất một lần mỗi phút, và chỉ giữ các số đó trong bộ nhớ.

Hàng không có số nào sẽ nói lý do, ví dụ `Network issue`, `Signed out`,
`Sign-in expired`, `Limited`, `No subscription`, `Updates when Codex runs`,
`Keychain access is off` hoặc `Refresh failed`.

### Dùng lượt đặt lại {#using-a-reset}

Tài khoản Claude và Codex có thể giữ các lượt đặt lại giới hạn. **Use reset** hiện
cho tài khoản đang dùng khi:

- một giới hạn đã cạn, hoặc với Claude là dịch vụ báo bạn đã chạm giới hạn
- tài khoản có sẵn một lượt đặt lại cho nó
- Zode biết được ai đang đăng nhập
- cửa sổ không phải cửa sổ remote, và với Claude thì **Check Claude usage** đang bật

Dùng là tốn một lượt đặt lại của tài khoản, và không hoàn tác được. Zode
luôn hỏi trước. Nếu Zode không xác nhận được chuyện gì đã xảy ra, nó báo rằng
lượt đặt lại có thể đã bị dùng. **Retry** gửi lại đúng request cũ, nên không tốn
thêm lượt thứ hai. Nút này vẫn còn, kể cả khi danh sách của tài khoản không còn
hiện lượt đó, cho tới khi dịch vụ cho biết kết quả hoặc giới hạn được gỡ. Lần thử
quá 8 ngày không có câu trả lời thì bị quên: lúc đó giới hạn tuần đã đầy lại, và
lần bấm tiếp theo là một lượt đặt lại mới.

## Menu bấm phải {#right-click-menu}

Bấm phải vào chỉ báo mở một menu có mỗi agent một ô tick, từ
**Claude Usage** tới **DeepSeek Balance**. Agent đã tắt thì không được đọc.

Menu của phần trống trên thanh trạng thái chỉ có một dòng **Agent Usage** bật tắt
tất cả cùng lúc. **Tắt hết sẽ gỡ chỉ báo**,
và menu của nó cũng mất theo. Dùng **Agent Usage**, Settings Editor
({#kb zode::OpenSettings}) hoặc
[file settings](./configuring-zode.md#settings-files) để lấy lại. Trước khi
sửa tay file đó, hãy bấm **Backup and Update** nếu Zode đề nghị, hoặc
ghi đủ mọi `*_usage_button` mà bạn quan tâm:
[bảy setting đầu còn quyết định cả các setting sau](./reference/all-settings.md).

Khi chưa thiết lập gì, chỉ báo đưa ra **Configure usage tracking**. Thẻ của nó
có **Connect an account** và **Hide from status bar**. Đã ẩn bằng cách này thì
ẩn vĩnh viễn.

## Số liệu đến từ đâu {#where-the-numbers-come-from}

Zode chạy chương trình của chính agent, hoặc hỏi nhà cung cấp bằng đăng nhập hay
key mà agent đã có sẵn. Mỗi thông tin xác thực chỉ gửi tới nhà cung cấp của nó.

Nhiều nguồn trong số này là **endpoint không có tài liệu**: Claude, đường dự phòng
của Codex, Gemini, OpenCode Go (key và console), Kimi, MiniMax, Grok, ZCode,
Cursor, Copilot và Mistral Vibe. Chúng có thể đổi hoặc ngừng chạy dù Zode không
đổi gì.

### Claude

Một request tới `api.anthropic.com` bằng access token của Claude Code. Trên macOS
token lấy từ keychain, và lấy từ `.credentials.json` khi keychain không có.
Trên hệ khác, token lấy từ `.credentials.json` trong `~/.claude`, hoặc trong
`CLAUDE_CONFIG_DIR` khi biến đó là đường dẫn đầy đủ. Khi bạn đã chọn một tài
khoản, đăng nhập của tài khoản đó được dùng.

Nó hiện các cửa sổ 5 giờ, tuần và Fable, usage credit, tên gói và lượt đặt lại.
Để hỏi về lượt đặt lại, Zode chạy `claude --version`.

Không hiện gì khi chưa ai đăng nhập hoặc gói không có cửa sổ hạn mức. Khi
`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN` hoặc `ANTHROPIC_API_KEY` được đặt,
bạn trả tiền theo key chứ không theo gói: Zode hiện chi tiêu ước tính hôm nay.
Điều này không áp dụng cho tài khoản bạn đã chọn.

**Khi một phiên đang chạy**, tab Claude Code cục bộ (CLI 2.1.80 trở lên) được gắn
một status line không in ra gì. Zode lấy số 5 giờ và số tuần từ đó,
nên chúng thay đổi theo lúc bạn làm việc mà không cần thêm request. Khi có status
line bất kỳ, Claude Code bỏ bớt vài gợi ý ở chân màn hình như `? for shortcuts`.
Tab không được gắn status line đó khi:

- **Claude Usage** đang tắt
- bạn hoặc tổ chức của bạn đã đặt status line, hoặc không đọc được một file
  settings có thể đã đặt nó
- môi trường của tab hoặc một file settings trỏ Claude Code sang đăng nhập, key,
  endpoint, nhà cung cấp hay thư mục cấu hình khác, hoặc đặt
  `apiKeyHelper`
- Zode không biết được ai đang đăng nhập
- trên Windows, không tìm thấy Git Bash

Báo cáo bị bỏ qua khi tab của nó chạy dưới tài khoản khác tài khoản đang chọn,
hoặc được mở trước khi bạn đăng nhập thành người khác.

**Check Claude usage** là công tắc trên trang tài khoản
(`claude_usage_polling`). Tắt đi thì Zode không gửi request nào bằng đăng nhập
Claude của bạn: không mức dùng, không credit, không tài khoản khác, không đặt
lại. Chỉ số 5 giờ và số tuần từ phiên đang chạy được hiện.

### Codex

Zode khởi động `codex app-server` và hỏi nó các giới hạn tốc độ của bạn, với
`CODEX_HOME` của tài khoản đã chọn. Khi nó không trả lời được, hoặc thiếu gì đó,
Zode đọc token trong `auth.json` của Codex và hỏi `chatgpt.com`. Zode không bao
giờ lưu hay đổi token đó. Các tài khoản khác chỉ được hỏi ở `chatgpt.com`. Token
bị từ chối ba lần thì chỉ được gửi lại khi bạn yêu cầu.

Nó hiện các cửa sổ Codex báo, tên gói, credit và lượt đặt lại. Khi đăng nhập
bằng API key, nó hiện chi tiêu ước tính hôm nay. Không hiện gì khi thiếu `codex`
hoặc chưa ai đăng nhập. Đăng nhập nằm trong keyring của hệ thống chỉ đọc được
qua `codex app-server`.

### Gemini

Một request tới `cloudcode-pa.googleapis.com` bằng đăng nhập Google trong
`~/.gemini/oauth_creds.json` (`GEMINI_CLI_HOME` đổi vị trí này). Project lấy từ
`GOOGLE_CLOUD_PROJECT` hoặc `GOOGLE_CLOUD_PROJECT_ID` khi được đặt. Nó hiện
model được dùng nhiều nhất. Zode không gia hạn đăng nhập đã hết hạn; đăng nhập
được gia hạn khi Gemini CLI chạy. Không có file đó thì không hiện gì.

### Antigravity

Zode chạy `agy usage --output-format json`, với `agy` 1.5.22 trở lên. Nó không
đọc thông tin xác thực. Nó hiện cửa sổ 5 giờ và cửa sổ tuần cho từng pool. Không
hiện gì khi thiếu `agy` hoặc chưa từng đăng nhập.

### OpenCode Go

Key là key bạn đã lưu trong Zode, nếu không thì key của chính OpenCode: cơ sở dữ
liệu `opencode.db`, rồi `OPENCODE_AUTH_CONTENT`, rồi `auth.json`, rồi
`OPENCODE_API_KEY`. Zode hỏi `opencode.ai` và hiện các cửa sổ 5 giờ, tuần và
tháng.

Nếu không key nào được trả lời mà bạn đã lưu session cookie, Zode đọc `opencode.ai`
console thay thế, gồm cả số dư Zen trả trước. Không có cả key lẫn cookie thì không
hiện gì.

### Kimi

Cần chương trình `kimi` hoặc `kimi-code`. Zode đọc đăng nhập trong
`KIMI_CODE_HOME` hoặc `~/.kimi-code` và hỏi `api.kimi.com`, hoặc địa chỉ trong
`config.toml` của Kimi, `KIMI_CODE_BASE_URL`. Bắt buộc dùng HTTPS. Nó hiện giới
hạn 5 giờ, tuần và tháng. Phiên đã hết hạn không được gia hạn: chạy `kimi`, rồi
làm mới. Thiếu chương trình hoặc đăng nhập thì không hiện gì.

### MiniMax

Cần một API key hoặc session cookie đã lưu. Key được dùng trước. Zode hỏi
`platform.minimax.io`, hoặc `minimaxi.com` với endpoint Trung Quốc
(thêm cả `minimax.cn` khi dùng cookie). Cookie phải chứa `_token`. Nó hiện cửa
sổ ngắn và cửa sổ tuần. Chưa lưu cái nào thì không hiện gì.

### Grok

Cần chương trình `grok`. Zode đọc `auth.json` trong `GROK_HOME` hoặc `~/.grok`
và hỏi `cli-chat-proxy.grok.com`, hoặc `GROK_CLI_CHAT_PROXY_BASE_URL`. Với đăng
nhập do Cursor cấp, nó chạy `grok usage --json`. Với đăng nhập đã hết hạn, nó
chạy `grok sessions list` để gia hạn, nhiều nhất một lần mỗi 5 phút. Nó hiện
cửa sổ tuần hoặc tháng. Thiếu chương trình hoặc đăng nhập thì không hiện
gì.

### ZCode

Đây là GLM Coding Plan. Zode dùng API key đã lưu, nếu không thì đăng nhập của
ứng dụng ZCode (`~/.zcode/v2`, hoặc `ZCODE_DATA_BASE_DIR`), nếu không nữa thì
`~/.zcode/cli/config.json` của ZCode CLI. Nó hỏi `api.z.ai` hoặc `open.bigmodel.cn` (file
của CLI còn có thể ghi `dev.bigmodel.cn`). Nó hiện cửa sổ 5 giờ, tuần, MCP theo
tháng và bậc của gói. Đăng nhập được keychain hệ thống niêm phong thì không đọc
được: hãy lưu một key thay thế. Không có key hay đăng nhập thì không hiện gì.

### Muse

Zode chạy `muse usage --json`, với `muse` 1.4.13 trở lên, và tắt tự cập nhật
cùng đăng nhập tự động cho lần chạy đó. Nó hiện cửa sổ phiên, cửa sổ tuần
và bậc. Không hiện gì khi thiếu `muse`, bản quá cũ, chưa đăng nhập hoặc
không có hạn mức.

### Mistral Vibe

Đăng nhập được tìm theo thứ tự: `MISTRAL_API_KEY`, file `.env` trong
`VIBE_HOME` hoặc `~/.vibe`, rồi keyring của hệ thống (một API key, rồi đăng nhập
qua trình duyệt của Vibe). Keyring chỉ được xem khi thư mục Vibe tồn tại, hoặc
khi bạn làm mới. Trên macOS không đọc được đăng nhập qua trình duyệt, và đọc một
mục key có thể làm bật hộp hỏi của keychain. Zode hỏi `api.mistral.ai` và hiện
ngân sách tháng. Chưa đăng nhập thì không hiện gì.

### Cursor

Token lấy từ `auth.json` của Cursor Agent (`~/.cursor` trên macOS,
`%APPDATA%\Cursor` trên Windows, `~/.config/cursor` trên Linux). Bản mới hơn giữ
nó trong keychain của macOS. Zode chỉ đọc ở đó khi
`cursor_usage_from_keychain` đặt là `true`, vì macOS sẽ hỏi bạn có cho phép không.
Zode hỏi `cursor.com` và hiện mức dùng gói trong chu kỳ tính phí, mức dùng theo
nhu cầu và tên gói. Không hiện gì khi Cursor Agent chưa đăng nhập.

### Copilot

Zode lấy đăng nhập từ `config.json` của Copilot CLI và chạy
`gh api /copilot_internal/user` cho nó, nên `gh` là bên giữ thông tin xác thực. Khi `gh`
không trả lời được, câu trả lời CLI đã cache được dùng nếu cũ nhất là một tuần. Nó
hiện AI credit, chat và completion, và tên gói. Không có đăng nhập Copilot CLI
thì không hiện gì.

### DeepSeek

Key là key bạn đã lưu, nếu không thì `DEEPSEEK_API_KEY`. Zode hỏi
`api.deepseek.com` và hiện số dư trả trước, không phải phần trăm. Không có key
thì không hiện gì.

## Nguồn mức dùng {#usage-sources}

Trang tài khoản của **Manage Agents** có mục **Usage sources**. Bốn thẻ trong đó
nhận key hoặc cookie:

| Thẻ             | Lưu được                | Trường khác                   |
| --------------- | ----------------------- | ----------------------------- |
| DeepSeek API    | API key                 |                               |
| MiniMax         | Session cookie, API key | Endpoint, group ID, tên model |
| OpenCode Go     | API key, session cookie | Workspace ID                  |
| GLM Coding Plan | API key                 | Trang của gói                 |

Gemini, Antigravity, Grok, Cursor, GitHub Copilot và Mistral Vibe có thẻ cho
biết CLI của chúng đã đăng nhập chưa, đăng nhập thế nào, và lần đọc gần nhất được gì.
Bạn đăng nhập bằng chính CLI đó.

Key hoặc cookie đã lưu không bao giờ được hiện lại. Bạn có thể thay hoặc xoá nó.
Giá trị đã lưu nằm trong kho thông tin xác thực của hệ thống, và mỗi kênh phát
hành (stable, preview, nightly) có kho riêng. Bản development giữ chúng dạng văn
bản thuần trong `development_credentials` ở thư mục cấu hình của Zode, trừ khi
`ZODE_DEVELOPMENT_USE_KEYCHAIN` được đặt. Các trường còn lại là
[setting](./reference/all-settings.md#agent-usage).

`DEEPSEEK_API_KEY`, `OPENCODE_API_KEY`, `OPENCODE_AUTH_CONTENT` và
`MISTRAL_API_KEY` được dùng mà không hỏi bạn, mỗi biến chỉ cho nhà cung cấp của nó.
Muốn ngừng, hãy tắt agent đó trong menu bấm phải.

## Khi nào được đọc {#when-it-is-read}

Khi một cửa sổ Zode đang được focus, các agent đang hiện được đọc mỗi 15 phút.
Quay lại Zode sẽ đọc lại nếu lần đọc trước đã quá 5 phút. Bấm làm mới thì đọc
ngay.

- Sau một lỗi, Claude, Codex, Antigravity, Kimi và Grok được thử lại sau
  30 giây, mỗi lần gấp đôi, tối đa 15 phút. Các agent còn lại chờ lần đọc đầy đủ kế tiếp.
  Lỗi cần bạn xử lý, như thiếu gói đăng ký hoặc đăng nhập, không được
  thử lại theo hẹn giờ.
- Zode chờ đúng thời gian header `Retry-After` của server yêu cầu. Sau khi bị
  giới hạn tốc độ, Claude chờ ít nhất 5 phút, rồi 15, 30 và 60 phút nếu lặp lại.
- Token Claude bị từ chối thì không được gửi lại. Việc đọc tiếp tục khi Claude
  Code có token mới.
- Số cũ được giữ, kèm dấu cảnh báo, trong 30 phút sau một lỗi thông thường,
  và tới 24 giờ sau khi bị giới hạn tốc độ hoặc trong lúc agent chưa gia hạn
  đăng nhập. Cửa sổ đã qua lúc đặt lại thì bị bỏ.

Trên macOS, khi hộp hỏi keychain cho Claude bị từ chối hoặc bị bỏ đó 25 giây,
Zode không hỏi lại cho tới khi bạn làm mới hoặc đăng nhập thành người khác.

## Số liệu giữ lại giữa các lần chạy {#numbers-kept-between-runs}

Zode lưu số gần nhất của Claude và Codex, nên chúng có trên thanh trạng thái
ngay khi khởi động. Chúng mang dấu cảnh báo cho tới khi được đọc mới. Chúng chỉ
được hiện khi vẫn chọn tài khoản đó, vẫn là người đó đăng nhập, số chưa quá
24 giờ và cửa sổ chưa được đặt lại.

### Lưu gì ở đâu {#what-is-stored-where}

Thư mục trạng thái là `~/.local/state/Zode` trên macOS, `~/.local/state/zode`
trên Linux và `%LOCALAPPDATA%\Zode` trên Windows.

| File hoặc nơi lưu                   | Nội dung                                                                                                                                     |
| ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent_usage.json`                  | Claude và Codex: phần trăm, giờ đặt lại, gói, giờ đọc, tài khoản đã băm. Không có tiền                                                       |
| `agent_usage.key`                   | Một giá trị ngẫu nhiên cho bản cài này, dùng khi băm                                                                                         |
| `agent_usage_readings.json`         | Lịch sử mô tả bên dưới                                                                                                                       |
| `agent_usage_resets.json`           | Lượt đặt lại đang dùng hoặc đã dùng: nhà cung cấp, người dùng đã băm, mã request và mã lượt, loại đặt lại, thời điểm. Không có token hay tên |
| Kho thông tin xác thực của hệ thống | Key và cookie bạn đã lưu                                                                                                                     |
| Cơ sở dữ liệu của Zode              | Key nào đã được lưu, và việc bạn đã ẩn thẻ thiết lập                                                                                         |

File khoá nằm cạnh các file JSON; file khoá cho key và cookie đã lưu nằm trong
thư mục cơ sở dữ liệu. Tổng token dùng để ước tính chi tiêu được
cache chung với dữ liệu của trang **Tokens & Cost**. Chương trình Zode chạy để
đọc mức dùng khởi động trong thư mục `usage-probe` ở thư mục tạm của Zode.

### Lịch sử {#history}

`agent_usage_readings.json` giữ 14 ngày phần trăm và giờ đặt lại cho từng
agent, tài khoản và cửa sổ, và lâu hơn sau một quãng nghỉ: khoảng không có lần
đọc nào chỉ tính nhiều nhất là một ngày. File từ phiên bản khác, hoặc file hỏng,
được đổi tên để kết thúc bằng `other-version.json` hoặc `damaged.json`, rồi một file mới bắt đầu. Tài khoản được băm: không có tên hay địa chỉ e-mail. Số
đọc của máy từ xa có kèm tên hiển thị của host đó.

Gỡ một tài khoản Claude hoặc Codex là xoá lịch sử của nó. **Quota history** trên
trang **Tokens & Cost** vẽ mỗi tài khoản một biểu đồ. Với các agent khác, Zode
không giữ danh sách tài khoản: nó phân biệt tài khoản của chúng theo lần đăng nhập,
key hoặc cookie đã trả lời, và ghi nhãn **Another sign-in** cho mọi biểu đồ trừ
biểu đồ của tài khoản đang đăng nhập. Key mới hoặc cookie dán lại có thể mở một
biểu đồ mới, lần đăng nhập được ghi lại mà không nêu người dùng cũng vậy. Copilot
và Muse không nêu tài khoản, nên mỗi agent có một biểu đồ, Antigravity cũng vậy
khi phần đăng nhập nằm trong keychain. Lịch sử ghi từ trước khi Zode phân biệt
các tài khoản này được vẽ trên biểu đồ của tài khoản thấy đầu tiên.

## Cửa sổ remote {#remote-windows}

Trong cửa sổ WSL, SSH hoặc dev container, chỉ báo hiện mức dùng của tài khoản
đăng nhập **trên host**, vì đó là tài khoản mà các agent của nó tiêu.
Nó không bao giờ quay về tài khoản trên máy này. Chỉ Claude và Codex được đọc
trên host. Khi Codex cần đường dự phòng ở đó, token của nó được đọc từ
host và gửi từ máy này tới `chatgpt.com`.

Khi không đọc được tài khoản của host, bảng mức dùng nói lý do. Cửa sổ mở trên
dự án chia sẻ của cộng tác viên thì giữ tài khoản của máy này.

## Nhiều tài khoản {#several-accounts}

Khi bạn đã chọn một tài khoản ở
[Quản lý agent](./managing-agents.md#accounts), số của Claude hoặc
Codex trong cửa sổ cục bộ là của tài khoản đó. Chọn tài khoản khác thì nó được đọc ngay.
Khi bạn đăng nhập thành người khác, số cũ bị bỏ.

Khi bật **Switch when the account in use runs out**, Zode chuyển sang tài khoản
khác khi một lần đọc cho thấy tài khoản đang dùng đã cạn. Lúc đó nó hỏi các tài
khoản khác, không chỉ khi danh sách đang mở.

Xem thêm: [Telemetry](./telemetry.md#agent-subscription-quota).
