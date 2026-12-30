---
title: Quản lý agent
description: Tài khoản, thêm agent, máy chủ MCP, skill, chi phí token, tự động hoá, agent khởi chạy agent khác, agent ngủ khi rảnh và agent vẫn chạy sau khi thoát Zode.
---

# Quản lý agent

**Manage** trong menu agent ở thanh bên, hoặc `agent: manage agents` trong
bảng lệnh, mở một cửa sổ cho những thứ các agent của bạn dùng chung. Các
trang được mô tả dưới đây, sau đó là những hành vi bật trong phần cài đặt.

## Accounts

Giữ nhiều tài khoản Claude Code và Codex, rồi chọn tài khoản mà agent
chạy. [OpenCode, Devin và Kimi Code](#opencode-devin-and-kimi-code) cũng
có thể có nhiều tài khoản, với vài điểm khác nêu bên dưới. **Add** hỏi tên rồi mở một terminal để CLI đăng nhập;
Zode không thấy bạn gõ gì trong đó.

Mỗi tài khoản có một thư mục cấu hình riêng trong thư mục dữ liệu của Zode, được truyền
cho CLI qua `CLAUDE_CONFIG_DIR` hoặc `CODEX_HOME`. Phiên, skill và các thư mục tương
tự là liên kết tới thư mục của bạn, nên tài khoản nào cũng thấy cùng một lịch sử, còn
file cài đặt được chép sang khi file của bạn đổi hoặc bị xoá. Nếu bản chép trong thư mục
của tài khoản đã bị sửa ở đó, Zode giữ nó lại thành `<name>.set-aside`
(rồi `<name>.set-aside-2`, v.v.) trước khi thay, trừ khi nội dung đó đã được giữ lại rồi. Những cài đặt chọn cách
đăng nhập, nhà cung cấp hoặc địa chỉ khác để gửi request thì không được chép. Phiên
đăng nhập của riêng bạn không bao giờ bị đổi.

- Lựa chọn áp dụng cho agent khởi chạy sau đó, trong dự án trên máy này. Agent đang chạy giữ tài khoản của nó cho tới khi
  được khởi động lại hoặc chạm giới hạn.
- Khi đã chọn một tài khoản, chỉ báo mức dùng hiển thị tài khoản đó.
- Bật **Switch when the account in use runs out** thì khi tài khoản đang dùng hết
  hạn mức, Zode chuyển sang tài khoản còn nhiều nhất và báo cho bạn. Zode kiểm
  tra nhiều nhất 15 phút một lần, và chỉ khi mức dùng đang được đọc. Agent chạm
  giới hạn cũng được chuyển; xem [Giới hạn mức dùng](#usage-limits).
- Không xoá được tài khoản khi còn agent chạy dưới nó, trong tab hay chạy
  nền, hoặc khi còn terminal đang đăng nhập vào nó.
- Xoá tài khoản Claude Code hoặc Codex còn xoá vĩnh viễn những gì chỉ thư mục của
  tài khoản đó có, như `file-history`, `plans` hay `history.jsonl`. Câu hỏi xác nhận
  liệt kê các mục đó, tối đa 8 mục rồi ghi còn bao nhiêu mục nữa. Những gì
  tài khoản dùng chung với thiết lập của bạn được giữ nguyên.
- Xoá một tài khoản Codex mà Codex lưu đăng nhập trong keyring của hệ thống thì
  Zode chạy thêm `codex logout` cho tài khoản đó. Nếu lệnh này lỗi, tài khoản vẫn
  bị xoá và mục trong keyring còn lại.

Hãy kiểm tra điều khoản gói của bạn có cho phép dùng nhiều tài khoản kiểu này không.

### OpenCode, Devin và Kimi Code

Ba CLI này cũng có thể có nhiều tài khoản, thêm ngay trên trang đó. Chúng khác hai CLI ở trên vì lưu phiên chung chỗ với
thông tin đăng nhập:

- **Tài khoản nào có phiên của tài khoản đó.** Các tài khoản không thấy phiên của nhau, và cũng không dùng chung phiên với
  đăng nhập sẵn có của bạn.
- **Mở tiếp một phiên thì quay về đúng tài khoản đã chạy nó**, dù hiện đang chọn tài khoản nào. Nếu tài khoản đó đã bị
  xoá, Zode báo cho bạn và không mở tiếp.
- **Xoá tài khoản là xoá cả đăng nhập lẫn các phiên của nó.** Zode hỏi trước, và
  việc này không thể hoàn tác. Zode chỉ xoá thư mục do chính nó tạo cho tài
  khoản, và từ chối nếu thư mục đó đã bị thay bằng một liên kết.
- **Không có chỉ báo mức dùng theo tài khoản và không tự chuyển tài khoản.** Hai tính năng này chỉ dành cho Claude Code và
  Codex.

Zode chỉ truyền thư mục của tài khoản cho agent mà nó khởi chạy: shell
của bạn vẫn dùng đăng nhập của bạn.

| CLI       | Biến đặt cho agent                               | Vẫn dùng chung với đăng nhập của bạn  |
| --------- | ------------------------------------------------ | ------------------------------------- |
| OpenCode  | `XDG_DATA_HOME`, `XDG_STATE_HOME`, `OPENCODE_DB` | Cài đặt, plugin và skill              |
| Devin     | `XDG_DATA_HOME`, `XDG_STATE_HOME`, `DEVIN_HOME`  | Cài đặt                               |
| Kimi Code | `KIMI_CODE_HOME`                                 | Không có gì: cài đặt bắt đầu từ trống |

Lệnh do agent chạy cũng nhận các biến này, nên công cụ nào đi theo
`XDG_DATA_HOME` sẽ để dữ liệu trong thư mục của tài khoản khi agent chạy nó.

Biến nào lấn át tài khoản, như `OPENCODE_API_KEY`,
`OPENCODE_AUTH_CONTENT` hoặc `KIMI_CODE_BASE_URL`, được để trống cho agent đó. Khoá
của nhà cung cấp mô hình, như `ANTHROPIC_API_KEY`, thì giữ nguyên: OpenCode dùng
được nhà cung cấp đó trong mọi tài khoản.

Tài khoản chỉ dùng cho dự án trên máy này. Trong dự án từ xa, các agent này
dùng đăng nhập có sẵn trên máy từ xa. Trên Windows không có tài khoản Devin, vì ở đó
CLI của Devin không theo các biến này.

Antigravity, Copilot và Gemini CLI không có tài khoản ở đây. Đăng nhập của chúng nằm,
hoặc có thể nằm, trong keychain của hệ thống, nên thư mục riêng không tách được
tài khoản này với tài khoản kia.

## Agents

Mọi agent mà Zode mở được. Các agent phổ biến luôn có trong menu; những
agent khác, như Aider, Cline, Crush, Kiro và Grok, xuất hiện khi lệnh
của chúng có trong `PATH`. **Install…** gõ lệnh cài của nhà cung cấp vào
terminal nhưng không chạy. Các lệnh này lấy từ tài liệu của nhà cung cấp,
Zode chưa thử từng CLI một.

**Check Versions** hỏi phiên bản của từng CLI đã cài, và với Claude Code,
Codex, Copilot, OpenCode, Gemini CLI, Qwen Code và Pi thì hỏi thêm npm
registry xem bản mới nhất là gì. Không có gì được kiểm tra hay gửi đi cho tới
khi bạn bấm. **Update…** gõ lệnh tự cập nhật của CLI vào terminal nhưng không
chạy; nút này hiện khi có bản mới hơn, hoặc khi Zode không xác định được.

## MCP servers

Một danh sách chung, đưa cho mọi agent nhận máy chủ MCP theo phiên: Claude Code,
Codex, GitHub Copilot và OpenCode, trong dự án trên máy này và trong WSL. Dán một
URL, một lệnh, một khối `mcpServers`, hoặc dòng `claude mcp add` từ README,
hay bấm một cái để thêm máy chủ có sẵn trong mục **Well-known servers**. Có thể tắt
một máy chủ cho tất cả hoặc cho từng agent.

Máy chủ bạn thêm bằng cách dán URL hay lệnh được đặt tên theo đoạn chữ đó. Nếu đã
có máy chủ khác mang tên ấy, máy chủ mới được thêm số vào sau. Tên do bạn tự đặt,
trong khối `mcpServers` hoặc bằng `claude mcp add <name>`,
thì thay máy chủ đang mang tên đó.

Máy chủ khai trong cài đặt riêng của agent được giữ nguyên và vẫn hoạt động. Thay
đổi áp dụng cho agent khởi chạy sau đó. Danh sách, kèm mọi khoá trong đó, được lưu dạng
văn bản ở `agent_mcp_servers.json` trong thư mục cài đặt của Zode.

Cấu hình máy chủ đưa cho mỗi tab agent nằm trong một thư mục riêng tư
`zode-mcp-*` ở thư mục tạm, và bị xoá khi đóng tab. Thư mục mà một Zode bị
tắt ngang để lại sẽ được xoá ở lần khởi động sau. Thư mục do các bản Zode cũ
để lại thì vẫn còn, và bạn có thể tự xoá khi không có Zode nào
đang chạy.

Codex chỉ nhận máy chủ qua dòng lệnh, mà chương trình khác đọc được, nên Zode đưa
cho nó các máy chủ chạy bằng lệnh qua một file riêng tư. Máy chủ ở xa có header
cũng đi theo đường đó: Codex chạy `zode --run-mcp`, và chính lệnh này nói chuyện
với máy chủ, nên cả header lẫn địa chỉ đều không nằm trên dòng lệnh
hay trong biến môi trường của Codex. Zode gửi các yêu cầu đó theo cài đặt proxy của mình và
từ chối chuyển hướng sang origin khác. Trong WSL, máy chủ như vậy bị bỏ ra khỏi lần
khởi chạy đó, và Zode báo cho bạn. Nếu máy chủ như vậy từ chối một yêu cầu (401),
agent được bảo hãy kiểm tra các header đã lưu cho nó, hoặc đăng nhập.

Máy chủ ở xa không có header thì được ghi thẳng trên dòng lệnh của Codex. Nó bị bỏ ra,
và Zode báo cho bạn:

- khi địa chỉ có tên người dùng, mật khẩu hoặc bất cứ gì sau dấu `?`,
  là chỗ người ta đặt khoá
- với Codex cài bằng npm trên Windows, khi địa chỉ có các ký tự
  như `&` hay `%`

Zode không phân biệt được khoá nằm trong đường dẫn của
địa chỉ, như `https://example.com/mcp/<key>`, với phần còn lại. Địa chỉ của máy chủ
không có header nằm trên dòng lệnh của Codex, chương trình khác trên máy
đọc được.

Codex không hỗ trợ máy chủ SSE.

### Đăng nhập vào máy chủ

Máy chủ ở xa đòi đăng nhập sẽ có nút **Sign In**. Nút này mở trình duyệt, và
đăng nhập một lần là mọi agent dùng được. **Sign Out** xoá thông tin đăng
nhập khỏi máy này, gỡ máy chủ khỏi danh sách cũng vậy. Agent đang chạy mất
quyền truy cập ngay từ yêu cầu kế tiếp. Zode không báo cho máy chủ biết, nên nếu
muốn chấm dứt phiên ở phía họ thì bạn làm trên trang web của họ.

- Token nằm trong kho mật khẩu của hệ thống: Keychain trên macOS, Credential
  Manager trên Windows, Secret Service trên Linux. Token không bao giờ được ghi vào
  `agent_mcp_servers.json`. Riêng bản Zode dành cho phát triển giữ chúng trong một
  file văn bản thường.
- Agent không nhận được token. Nó nhận một lệnh của Zode; lệnh này
  chuyển tin nhắn tới máy chủ và tự thêm token, chỉ cho đúng địa
  chỉ bạn đã thêm.
- Mọi agent Zode khởi chạy trên máy này đều dùng được máy chủ dưới tên bạn, trừ khi
  bạn tắt máy chủ cho agent đó.
- Đăng nhập không dùng được trong dự án WSL và SSH. Trong WSL, máy chủ bị bỏ ra và Zode báo cho bạn. Agent trong dự án
  SSH không nhận máy chủ nào từ danh sách này.

Có máy chủ chỉ nhận khoá, hoặc chỉ cho các chương trình đã được duyệt vào. Khi
không đăng nhập được, Zode sẽ báo. Nếu nhà cung cấp có cấp khoá, hãy khai khoá đó
dưới dạng header.

### Kiểm tra máy chủ

**Check** khởi chạy hoặc kết nối tới máy chủ, đếm số công cụ rồi đóng lại.
Sau 15 giây không xong thì dừng và cho biết lỗi ở đâu. Zode tự kiểm tra
máy chủ ở xa khi bạn thêm nó hoặc vừa đăng nhập, còn lệnh thì chỉ chạy khi
bạn bấm nút hoặc khởi chạy agent. Máy chủ SSE kiểu cũ không kiểm tra và
không đăng nhập được.

### Chép máy chủ từ các agent

**Look for Servers** liệt kê máy chủ trong cài đặt của Claude Code, Codex,
GitHub Copilot và OpenCode, cùng những máy chủ Claude Code có cho dự án đang
mở, kể cả trong `.mcp.json`. Mỗi máy chủ hiện kèm file chứa nó. Đánh dấu những
cái cần chép; không có gì được đánh dấu sẵn, và file của agent chỉ được đọc.

Trong file của riêng bạn, giá trị trông giống khoá hiện thành `••••`, nhưng vẫn
được chép theo máy chủ. Máy chủ trong file của dự án có thể do người khác viết
nên được hiện đầy đủ, kể cả khoá: hãy đọc kỹ lệnh nó chạy trước khi đánh dấu.
Máy chủ đã có trong danh sách không bao giờ bị ghi đè: bản chép trùng tên sẽ có
thêm số ở cuối.

## Skills

Hiển thị skill trong thư mục riêng của từng agent, và cài thêm từ một repository
Git hoặc một thư mục trên máy này: nhập `owner/repository`, một địa chỉ hoặc đường
dẫn đầy đủ của thư mục, chọn agent, rồi bấm **Install**
ở những skill bạn muốn. Không có gì được cài cho tới khi bạn bấm, và không có gì
trong repository được chạy.

**Show Files** liệt kê những gì skill sẽ cài, kèm kích thước, và mở được bất kỳ file
nào trong đó ở chế độ chỉ đọc. Mở một file thì cửa sổ đóng lại; mở lại **Skills** thì
danh sách vẫn còn đó. Thứ được cài là đúng bản đã tải về và hiển thị, kể cả khi
repository đã đổi sau đó. Nếu các file đã tải về bị đổi sau khi được liệt kê, **Install** từ chối cho tới khi bạn liệt kê lại, dù danh sách đang ẩn hay hiện.

Repository lớn hơn 500 MB, hoặc tải quá hai phút, thì bị bỏ. Địa chỉ
có tên người dùng, mật khẩu hoặc dấu `?` bị từ chối: hãy để việc đăng
nhập cho credential helper của git.

**Update** và **Remove** có cho các skill do Zode cài. **Update** tải lại
skill rồi cho xem commit cũ, commit mới và các file được thêm, bị sửa
và bị xoá. Chưa bấm **Replace** thì chưa thay gì, còn nếu không có gì đổi
thì Zode báo skill đã là bản mới nhất. Với skill cài từ thư mục, hoặc do bản
Zode cũ hơn cài, không biết được phiên bản đã cài nên mọi file đều được liệt kê.
Cập nhật áp dụng cho mọi agent đã cài skill đó; nếu một trong các bản ấy
đã bị sửa thì không bản nào bị thay. Bản nào bạn gỡ trong lúc Zode đang hỏi thì không được đặt lại, và Zode nêu tên agent của nó. Skill đã đổi
tên trong repository được cập nhật vào đúng thư mục đã cài. Skill bạn đã
sửa thì không bị ghi đè hay xoá, skill trùng tên nhưng đến từ
nơi khác cũng vậy. **Update** và **Remove** cũng từ chối khi thư mục của skill
có `.git` hoặc bất cứ thứ gì khác không do Zode cài.

## Tokens & Cost

Lượng token mà các phiên Claude Code và Codex trên máy này đã dùng trong 7, 30
hoặc 90 ngày qua, theo model, dự án và ngày, đọc từ transcript của chúng. Chi phí
là số tiền lượng token đó tương đương theo giá API, không phải số tiền gói thuê
bao tính. Model mà Zode không biết giá vẫn được đếm token nhưng không tính vào
chi phí.

## Team Work

Các task mà agent giao cho nhau, kèm mỗi task đang chờ gì và kết thúc ra sao,
model và effort được giao, và các câu hỏi chúng dành cho bạn. Xem [Agent
khởi chạy agent khác](#agents-that-start-agents).

## Automations

Khởi chạy một agent với một prompt:

- **theo lịch**: một dòng cron như `0 9 * * 1-5`, hoặc `@hourly`, `@daily` (9:00),
  `@weekly` (thứ Hai, 9:00), theo giờ địa phương của bạn
- **cho mỗi issue hoặc pull request mới trên GitHub** của một repository, kiểm
  tra 5 phút một lần bằng lệnh `gh`, tối đa ba cái mỗi lần. `{{number}}`
  và `{{url}}` trong prompt thay cho cái đang xử lý.

Một lệnh tuỳ chọn chạy trong dự án trước, và nếu nó lỗi thì lần
chạy bị bỏ. Agent mở trong một tab của dự án; dự án chưa mở sẽ được
mở phía sau cửa sổ hiện tại.

Prompt đầu tiên bắt đầu bằng `!` được gửi sau dòng chữ `Your task:`, với mọi
agent, để không CLI nào hiểu nó là lệnh shell.

**Model** và **Effort** khởi chạy CLI của agent với model hoặc mức effort khác
với cài đặt bạn đã đặt cho nó. Hai ô này được kiểm tra khi lưu. Trong các agent
mà [tự động hoá khởi chạy được](#automations), Claude Code và Codex nhận cả hai,
các agent còn lại không nhận ô nào.

Bật **A worktree for each run** thì mỗi agent làm việc trên một nhánh mới,
đặt tên theo tự động hoá, trong một thư mục riêng, giống
như [agent do agent khác khởi chạy](#agents-that-start-agents). Nhánh tách
từ commit hiện tại của dự án, hoặc từ **Base branch** bạn nhập; nhánh này
được tìm lúc lần chạy bắt đầu. Lệnh chạy trước vẫn chạy trong dự án.
Zode không bao giờ xoá các worktree này: cái nào xong việc thì bạn tự xoá.

Tự động hoá chỉ chạy khi Zode đang chạy. Lần chạy theo lịch bị lỡ không quá một
giờ vẫn được chạy khi mở Zode, một lần dù lỡ bao nhiêu lượt; quá thời gian đó thì
được ghi là đã lỡ.

Khi mở hai Zode, chẳng hạn hai kênh phát hành, chúng dùng chung một danh
sách. Cái mở trước chạy danh sách. Cái kia hiển thị, sửa được, báo rằng nó
không chạy, và tiếp quản khi cái đầu thoát.

Khi đang có 16 agent do tự động hoá hoặc do agent khác khởi chạy, tự động hoá không khởi chạy thêm. Issue và pull request
mới chờ lượt kiểm tra sau.
Chỉ agent đang làm việc hoặc đang khởi động mới được tính, nên một agent đang rảnh
làm việc trở lại có thể đẩy con số vượt quá 16.

Agent do tự động hoá hoặc agent khác khởi chạy bắt buộc phải hỏi xin quyền, kể cả
trong checkout đã đặt bỏ qua câu hỏi. Zode chỉ bắt được những agent sau phải hỏi:

- **Claude Code** chạy ở chế độ quyền mặc định. Các quy tắc cho phép của riêng bạn
  vẫn áp dụng.
- **Codex** xin phê duyệt khi cần, trong sandbox chỉ đọc. Những gì sandbox đó
  cho làm, và các lệnh quy tắc của bạn cho phép, vẫn chạy mà không hỏi.
- **Gemini CLI** và **Qwen Code** chạy ở chế độ phê duyệt mặc định. Những gì bạn
  đã cho phép sẵn trong đó vẫn chạy mà không hỏi.
- **goose** chạy ở chế độ approve. Công cụ bạn đã đánh dấu "Always Allow" vẫn chạy.
  Nó được bảo qua một biến môi trường, mà máy Windows kết nối qua SSH thì không
  được truyền biến này, nên ở đó goose không được khởi chạy kiểu này.

Mọi agent khác, trong đó có GitHub Copilot và OpenCode, không được khởi chạy kiểu
này. Agent nào cũng vậy khi Zode không lưu được bản ghi rằng không ai trông nó.
Tab, lịch sử chạy và câu trả lời cho agent đã yêu cầu đều nói rõ lý do.

Cuộc trò chuyện khởi chạy kiểu này vẫn hỏi ở bất cứ nơi nào nó được mở lại: từ
lịch sử chạy hay lịch sử phiên, trong bản fork, khi chuyển giao cho agent khác và
sau khi khởi động lại, cho tới khi chính bạn tắt câu hỏi cho nó. Vì vậy nó có thể dừng lại
chờ bạn. Với trigger GitHub, hãy nhớ rằng ai mở được issue là
quyết định được agent đọc gì.

Cuộc trò chuyện bạn tự mở với cùng agent, trong cùng thư mục, khi một lần chạy như
vậy đang diễn ra cũng được xử lý y như thế cho tới khi bạn tắt câu hỏi cho nó,
vì Zode không phân biệt được hai bên.

Dưới mỗi tự động hoá là kết quả lần chạy gần nhất. **History** liệt kê các lần chạy,
mới nhất trước, mỗi lần 20 dòng: chạy lúc nào, do đâu mà chạy, kết thúc ra sao, mất
bao lâu và nhánh nào. Lần chạy được tính là xong khi agent kết thúc một lượt.
Agent không báo cho Zode biết lúc hết lượt thì vẫn hiện là đang chạy cho tới khi
CLI thoát hoặc bạn đóng tab. Lần chạy còn dang dở lúc thoát Zode được ghi là kết thúc
cùng Zode. Zode giữ 200 lần chạy gần nhất, tính chung mọi tự động hoá.

**Open** hiện tab của lần chạy, hoặc mở lại phiên của nó nếu Zode biết đó là
phiên nào. **Run Again**, có ở lần chạy bị lỗi hoặc bị bỏ, khởi chạy agent
cho đúng issue hoặc pull request đó, với prompt đang lưu lúc này.

Bản Zode cũ hơn các cài đặt này mà dùng chung danh sách thì không biết model,
effort và worktree, và sẽ làm mất chúng khi lưu danh sách. Nếu chính bản
cũ đó đang chạy các tự động hoá thì agent làm việc ngay trong project.

## Background

Liệt kê các agent được `keep_running` (bên dưới) giữ chạy, kể cả những agent chưa
được mở lại tab. **Stop** hỏi lại trước: nó kết thúc agent ngay, dù agent đang làm
gì.

Bên dưới là các [terminal vẫn chạy tiếp](./terminal.md#terminals-that-keep-running), kèm thư mục và chương trình đang
chạy. **Open** mở terminal đó trong dự án của nó.

## Activity

Những gì agent ở mọi cửa sổ đã làm kể từ khi Zode khởi động, mới nhất ở
trên: một lượt bắt đầu hoặc xong, một câu xin quyền, một agent lỗi hoặc kết
thúc. **Open Tab** đưa bạn tới tab đó. Danh sách chỉ nằm trong bộ nhớ, giữ 500
mục gần nhất, và **Clear** xoá sạch. Lượt do chính bạn ngắt không được ghi
là đã xong.

## Agent khởi chạy agent khác

Bật `agents.orchestration` thì agent có công cụ để khởi chạy agent khác với
một task, chờ chúng, trao đổi tin nhắn, đọc màn hình và dừng chúng. Mỗi agent
làm trong một tab riêng, cùng thư mục trừ khi agent đầu chỉ định một thư mục
khác bên trong dự án. Một agent chỉ với tới được những agent nó đã khởi chạy
và agent đã khởi chạy nó.

Lời agent này nói với agent kia được đánh dấu từng dòng là lời của agent, nên không
thể nhầm với lời của bạn. Hai agent trao đổi được tối đa 100 tin nhắn về một task. Một
agent có thể có 6 agent khác làm việc cùng lúc, và 12 agent còn mở kể cả những agent
đã xong: nó kết thúc được chúng, hoặc bạn làm. Task
đã lên kế hoạch trước khi chạm giới hạn vẫn được khởi chạy.

Agent kết thúc lượt của mình sẽ được báo trong tab khi có tin mới, nhưng chỉ
khi Zode biết được lúc nào agent đó đang xin quyền. OpenCode 1, cùng Codex
và Copilot trên Windows, không cho biết: chúng phải chờ tin ngay trong lượt,
hoặc bạn bảo chúng kiểm tra tin nhắn. Tắt cài đặt này thì agent đã có công cụ cũng
không khởi chạy thêm được.

Trong dự án trên máy khác hoặc trong WSL, agent được khởi chạy trong thư mục của agent đã khởi chạy nó, không phải thư mục
khác của dự án.

**Chuỗi task.** Một task có thể chờ các task khác. Zode khởi chạy nó khi tất
cả đã thành công và đưa cho nó báo cáo của chúng. Nếu một task thất bại, bị dừng
hoặc kết thúc mà không báo cáo, các task phụ thuộc vào nó bị bỏ qua, và agent
lên kế hoạch được báo.

**Model và effort.** Agent có thể chỉ định model và mức suy luận (effort) cho
agent nó khởi chạy. Zode truyền chúng cho CLI của agent đó dưới dạng cờ khi khởi
chạy, và chúng đi theo tab trong suốt thời gian Zode còn mở. Task đang chờ cũng nhận
đúng như vậy khi bắt đầu.

| Agent       | Model     | Effort                                                                      |
| ----------- | --------- | --------------------------------------------------------------------------- |
| Claude Code | `--model` | `--effort`: `low`, `medium`, `high`, `xhigh`, `max`                         |
| Codex       | `--model` | `-c model_reasoning_effort=`: từ `minimal` tới `max`, `ultra`, `persistent` |
| Gemini CLI  | không có  | không có                                                                    |
| Qwen Code   | không có  | không có                                                                    |
| goose       | không có  | không có                                                                    |

Yêu cầu thứ mà CLI không có cờ thì bị từ chối, và không agent nào được khởi chạy.
Tên model được truyền nguyên như đã viết, nên tên mà CLI hoặc tài khoản của bạn
không có sẽ hiện ra thành lỗi của chính CLI đó trong tab. Model nào nhận mức effort nào
cũng do CLI quyết định.

**Thử lại.** Agent có thể chạy lại một task của mình đã thất bại, kết
thúc mà không báo cáo, bị dừng hoặc bị bỏ qua, kèm ghi chú về chỗ
cần làm khác đi. Lần thử mới là một task mới với cùng agent, yêu cầu,
thư mục, worktree, model và effort, và tính vào cùng các giới hạn. Những
task chờ task cũ đã bị bỏ qua và vẫn như vậy cho tới khi chúng cũng được
thử lại; khi đó chúng chờ lần thử mới. Tab của agent trước vẫn để mở.

**Quyết định.** Agent có thể hỏi bạn một câu, và giữ một task lại cho tới
khi bạn trả lời đúng một đáp án nào đó. Câu hỏi hiện phía trên terminal của
agent và ở trang **Team Work**; chỉ bạn trả lời được. Đóng tab của agent thì các
câu hỏi của nó và các task chưa bắt đầu bị huỷ.

**Worktree.** Agent có thể được khởi chạy trong một Git worktree riêng,
trên nhánh mới tên `agent-…` tách từ commit cuối, để các agent không sửa cùng
một file. Thay đổi chưa commit không có trong đó. Vị trí thư mục theo
`git.worktree_directory`. Zode không merge hay xoá các worktree này; hãy làm
từ bảng nhánh. Bật `agents.own_worktree` thì mọi agent được khởi chạy đều có
worktree riêng, trừ khi agent khởi chạy nói khác. Khi Git lỗi giữa chừng, nhánh
mới hoặc thư mục của nó có thể còn lại; thông báo nêu tên cả hai. Agent có thể hỏi bạn có
tin thư mục mới không.

**Trạng thái.** Agent có thể đặt trạng thái và một ghi chú một dòng lên thẻ của
worktree nó trong bảng **Branches**, để bạn biết nó làm tới đâu. Xem [Ghi
chú và trạng thái](./git.md#notes-and-status).

Mỗi agent khởi chạy kiểu này tiêu token riêng và bắt buộc phải hỏi xin quyền,
nên chỉ những agent [bắt được phải hỏi](#automations) mới được khởi chạy. Các công cụ này
dành cho Claude Code, Codex, GitHub Copilot và OpenCode.

## Agent dùng simulator

Bật `devices.agent_tools` thì agent trong dự án trên máy này chụp được màn hình simulator
hoặc emulator đang chạy, cài app của bạn lên đó và đọc log; với emulator Android
nó còn bấm, vuốt và gõ chữ được. Zode hỏi trước khi agent dùng một máy không phải do
dự án của bạn bật, và bạn thu lại quyền ngay trong bảng Devices. Xem
[Thiết bị](./devices.md).

## Giới hạn mức dùng

Khi tab Claude Code hoặc Codex trong dự án trên máy này dừng vì chạm giới hạn mức dùng, một thanh phía trên terminal báo
điều đó, và:

1. Nếu bật **Switch when the account in use runs out** và còn tài khoản khác
   còn hạn mức, agent được khởi động lại trên cùng cuộc hội thoại bằng tài
   khoản đó và được bảo làm tiếp. Nó không quay lại tài khoản đã cạn trước
   khi tài khoản đó được đặt lại.
2. Nếu không, khi bật `agents.continue_after_limit` (mặc định bật), agent
   được bảo làm tiếp khoảng một phút sau khi giới hạn đặt lại, miễn là Zode
   đang mở. **Don't Continue** trên thanh tắt việc đó cho lần này, còn
   **Continue Now** làm ngay. Trong phiên bạn mở lại, tính năng này tắt cho
   tới khi bạn chọn **Continue After Reset**.

Agent không được cho làm tiếp khi thứ bạn gõ còn nằm ở dấu nhắc hoặc có thể còn đó, như
sau khi chọn trong danh sách bằng phím mũi tên, cho tới khi bạn gửi gì đó hoặc bấm
Ctrl-C ở đó. Cũng không khi nó đang hỏi điều gì, hoặc khi giới hạn đã đặt lại hơn một ngày trước. Zode đọc giới hạn từ
transcript của Claude Code và từ màn hình của Codex, nên nếu phiên bản CLI mới
đổi câu chữ thì Zode không nhận ra cho tới khi được cập nhật.

Tab Codex chỉ được chuyển sang tài khoản khác khi Zode biết chắc phiên nào là của
nó: khi không có tab Codex nào khác chạy trong cùng thư mục và chỉ có một phiên
của thư mục đó được ghi từ lúc tab bắt đầu. Nếu không, nó chờ giới hạn đặt lại.
Agent Codex vẫn chạy trong lúc Zode đóng thì chưa được coi là chạm giới hạn cho tới
khi có gì đó được gửi cho nó.

## Agent ngủ khi rảnh

Bật `agents.hibernate_idle` thì tab Claude Code đã rảnh và khuất khỏi
tầm nhìn quá `agents.hibernate_after_minutes` phút sẽ bị kết thúc tiến
trình, nhờ đó trả lại bộ nhớ. Mở tab là nó chạy lại trên cùng phiên
và tài khoản, tin nhắn từ agent khác cũng vậy.

Agent được để chạy khi nó đang làm việc, đang chờ duyệt, đang chạy
subagent, đang chờ giới hạn mức dùng đặt lại, thuộc một nhóm agent, hoặc
đang giữ thứ bạn đã gõ mà chưa gửi. Agent vẫn chạy trong lúc Zode đóng
được để yên cho tới khi nó làm xong một lượt. Zode không thấy được các lệnh agent để chạy nền, chẳng hạn máy
chủ phát triển: chúng kết thúc cùng agent.

### Codex và OpenCode (thử nghiệm)

`agents.hibernate_idle_codex` và `agents.hibernate_idle_opencode` làm điều
tương tự cho hai agent này, mỗi cái bật riêng, sau cùng số phút đó. Tab
chỉ ngủ khi đủ tất cả các điều sau:

- nó được mở trên một phiên có sẵn, nên Zode biết phải mở lại phiên nào;
- từ lúc CLI khởi động đã có ít nhất một lượt chạy xong, kho dữ liệu của phiên có ghi lượt đó, và không còn subagent nào
  đang làm;
- không có hộp thoại xin quyền, bạn chưa gõ gì kể từ khi lượt đó bắt
  đầu, và tab đang khuất;
- không còn tiến trình nào khởi chạy từ lượt đầu tiên đó đang chạy
  dưới CLI. Lệnh agent để chạy nền sẽ giữ nó thức, và máy chủ mà CLI
  chỉ bật khi cần cũng vậy.

Chỉ cần một điều trong số đó không xác định được là agent vẫn thức. Tab bạn mở mới
không bao giờ ngủ. Hook của Codex không chạy trên Windows nên Codex không ngủ ở đó, còn
kho dữ liệu OpenCode cũ hơn phiên bản 2 thì không cho biết cái gì đang chạy. Copilot
không bao giờ bị cho ngủ: không có gì cho biết subagent của nó có đang chạy hay
không.

## Agent vẫn chạy tiếp

Bật `agents.keep_running` thì agent trong dự án trên máy này do một tiến trình
Zode thứ hai, không cửa sổ, chạy. Thoát Zode thì chúng vẫn làm việc; mở lại thì tab
của chúng hiển thị đúng trạng thái hiện tại. Đóng tab vẫn kết thúc agent của nó, và
tiến trình kia thoát khi không còn agent nào.

Sau khi khởi động lại, agent vẫn đang chạy:

- không còn công cụ trình duyệt, công cụ thiết bị và công cụ khởi
  chạy agent, vì chúng thuộc về Zode đã thoát. Khởi động lại agent
  để có lại.
- hiển thị trạng thái đọc từ màn hình thay vì từ hook.
- có thể mất các máy chủ MCP khi bắt đầu cuộc hội thoại mới, cho tới khi được khởi
  động lại. Lần khởi động sau khi Zode bị crash cũng vậy.

Một phiên không được mở lần thứ hai khi agent ở tab khác hoặc chạy nền đang
dùng nó, hoặc có thể đang dùng: hãy đóng tab đó, hoặc dừng agent ở trang
**Background** trước. Codex không cho biết nó đang ở phiên nào, nên agent đã
chạy trong cùng thư mục từ trước lần ghi cuối của phiên cũng có thể đang dùng.

Agent không sống qua việc đăng xuất hay khởi động lại máy. Cập nhật Zode trong lúc chúng
chạy có thể kết thúc chúng.

## Cài đặt

Trong Settings Editor chúng nằm ở trang **Agents**, hoặc trong file cài đặt của bạn:

```json [settings]
{
  "agents": {
    "orchestration": false,
    "own_worktree": false,
    "continue_after_limit": true,
    "hibernate_idle": false,
    "hibernate_idle_codex": false,
    "hibernate_idle_opencode": false,
    "hibernate_after_minutes": 30,
    "keep_running": false
  }
}
```
