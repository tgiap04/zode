---
title: REPL - Jupyter Kernels in Zode
description: Run code interactively in Zode with built-in Jupyter kernel support. Execute Python, TypeScript, R, and more inline.
---

# REPL

## Bắt đầu

REPL tích hợp sẵn của Zode dùng [Jupyter kernel](https://docs.jupyter.org/en/latest/projects/kernels.html) để bạn chạy code tương tác ngay trong các file soạn thảo thông thường.

<figure style="width: 100%; margin: 0; overflow: hidden; border-top-left-radius: 2px; border-top-right-radius: 2px;">
    <video loop controls playsinline>
        <source
            src="https://customer-snccc0j9v3kfzkif.cloudflarestream.com/aec66e79f23d6d1a0bee5e388a3f17cc/downloads/default.mp4"
            type='video/webm; codecs="vp8.0, vorbis"'
        />
        <source
            src="https://customer-snccc0j9v3kfzkif.cloudflarestream.com/aec66e79f23d6d1a0bee5e388a3f17cc/downloads/default.mp4"
            type='video/mp4; codecs="avc1.4D401E, mp4a.40.2"'
        />
        <source
          src="https://zed.dev/img/post/repl/typescript-deno-kernel-markdown.png"
          type="image/png"
        />
    </video>
</figure>

## Cài đặt

Zode hỗ trợ chạy code bằng nhiều ngôn ngữ. Để bắt đầu, bạn cần cài kernel cho ngôn ngữ muốn dùng.

**Các ngôn ngữ hiện được hỗ trợ:**

- [Python (ipykernel)](#python)
- [TypeScript (Deno)](#typescript-deno)
- [R (Ark)](#r-ark)
- [R (Xeus)](#r-xeus)
- [Julia](#julia)
- [Scala (Almond)](#scala)

Sau khi cài, bạn có thể dùng REPL trong các file của ngôn ngữ tương ứng, hoặc những nơi khác có hỗ trợ ngôn ngữ đó, chẳng hạn Markdown. Nếu vừa thêm kernel, hãy chạy lệnh `repl: refresh kernelspecs` để chúng xuất hiện trong trình soạn thảo.

## Dùng REPL

Để khởi động REPL, mở file của ngôn ngữ bạn muốn dùng và chạy lệnh `repl: run` (mặc định là `ctrl-shift-enter` trên macOS) để chạy một khối, vùng chọn hoặc một dòng. Bạn cũng có thể nhấn biểu tượng REPL trên thanh công cụ.

Lệnh `repl: run` sẽ chạy trên vùng chọn của bạn, và kết quả hiện bên dưới vùng chọn.

Có thể xóa kết quả bằng lệnh `repl: clear outputs`, hoặc từ menu REPL trên thanh công cụ.

Các nút cạnh kết quả dạng văn bản sao chép nó và mở nó trong một tab. Giống như trong [notebook](#notebooks), tab đó chứa những gì đã in ra tính tới lúc mở: những gì cell in thêm sau đó không được thêm vào.

### Chế độ cell

Zode hỗ trợ [notebook dạng script](https://jupytext.readthedocs.io/en/latest/formats-scripts.html) với dấu phân cách cell `# %%` trong Python và `// %%` trong TypeScript. Nhờ đó bạn viết code trong một file duy nhất và chạy như một notebook, từng cell một.

Lệnh `repl: run` sẽ chạy mỗi khối code giữa các dấu `# %%` như một cell riêng.

```python
# %% Cell 1
import time
import numpy as np

# %% Cell 2
import matplotlib.pyplot as plt
import matplotlib.pyplot as plt
from matplotlib import style
style.use('ggplot')
```

## Notebook {#notebooks}

File `.ipynb` mở ra dưới dạng notebook: một cột các cell code và Markdown, mỗi cell code kèm kết quả đã lưu trong file. Notebook dùng chung kernel với REPL, nên các bước cài đặt ở trên cũng áp dụng cho nó.

Mở notebook không chạy gì cả. Kernel chỉ khởi động khi bạn chạy cell lần đầu: Zode dùng kernel mà notebook ghi tên nếu máy bạn có, không thì kernel của ngôn ngữ notebook, không nữa thì hỏi bạn chọn. Kernel chạy trong chính thư mục của notebook và dừng khi bạn đóng notebook. Nếu kernel không khởi động được hoặc tự dừng, một thông báo sẽ cho biết lý do.

Giống Jupyter, notebook có hai chế độ. Ở **chế độ lệnh**, phím tác động lên cả cell; `Enter` đưa con trỏ vào cell đang chọn, tức **chế độ sửa**, và `Escape` thoát ra. Chỉ thao tác của bạn mới rời chế độ sửa: `Escape`, chạy cell bằng `shift-enter`, hoặc bấm vào khoảng trống cạnh các cell. Trả lời một hộp hỏi, đổi tab, hay rời cửa sổ rồi quay lại thì bạn vẫn gõ tiếp trong cell đó, và cell Markdown đang sửa vẫn mở cho tới lúc ấy.

| Phím (macOS)          | Phím (Linux, Windows) | Tác dụng                    |
| --------------------- | --------------------- | --------------------------- |
| `shift-enter`         | `shift-enter`         | Chạy cell rồi sang cell kế  |
| `cmd-enter`           | `ctrl-enter`          | Chạy cell                   |
| `cmd-shift-enter`     | `ctrl-shift-enter`    | Chạy mọi cell               |
| `alt-up` / `alt-down` | `alt-up` / `alt-down` | Đưa cell lên hoặc xuống     |
| `cmd-m`               | `ctrl-m`              | Thêm cell code bên dưới     |
| `cmd-shift-m`         | `ctrl-shift-m`        | Thêm cell Markdown bên dưới |
| `cmd-shift-r`         | `ctrl-shift-r`        | Khởi động lại kernel        |

Chỉ ở chế độ lệnh:

| Phím                      | Tác dụng                                                   |
| ------------------------- | ---------------------------------------------------------- |
| `up` / `down`             | Chọn cell phía trên hoặc phía dưới                         |
| `a` / `b`                 | Thêm cell code phía trên hoặc phía dưới, và gõ luôn vào đó |
| `d d`                     | Xoá cell                                                   |
| `m` / `y`                 | Đổi cell thành Markdown hoặc thành code                    |
| `z`, `cmd-z`, `ctrl-z`    | Hoàn tác lần xoá hoặc đổi kiểu cell gần nhất               |
| `shift-z`                 | Làm lại                                                    |
| `cmd-shift-z`, `cmd-y`    | Như trên, trên macOS                                       |
| `ctrl-shift-z`, `ctrl-y`  | Như trên, trên Linux và Windows                            |
| `cmd-c` (macOS), `ctrl-c` | Ngắt kernel; trong cell thì phím này vẫn là sao chép       |

Khi bật Vim mode, `a` vào chế độ sửa, còn `o` và `shift-o` thêm cell phía dưới và phía trên, `u` và `ctrl-r` cũng hoàn tác và làm lại việc xoá và đổi kiểu. Các nút cạnh cell làm cùng những việc đó, và `notebook: clear outputs` xoá sạch mọi kết quả.

Lưu sẽ ghi lại file `.ipynb` cùng các kết quả đang có. Notebook bạn chưa đổi gì thì file được giữ nguyên từng byte. File giữ nguyên kiểu thụt lề và ký tự xuống dòng, và kết quả nào bạn không chạy lại thì được ghi lại đúng như trong file. Nếu file đổi trên đĩa trong lúc notebook còn thay đổi chưa lưu, Zode hỏi trước khi ghi đè; notebook không có thay đổi chưa lưu thì tự nạp lại. Nạp lại không dời bàn phím đi đâu: đang gõ trong cell nào thì bạn gõ tiếp trong cell đó (nếu cell đó không còn thì là cell đang ở vị trí của nó), còn đang ở chế độ lệnh thì vẫn ở chế độ lệnh. File trên đĩa không còn là bản notebook đã đọc thì không bị ghi đè khi chưa hỏi, kể cả khi Zode chưa kịp nhận ra thay đổi: lần lưu bị từ chối, và lưu lại sẽ hỏi bạn giữ bản nào. Còn một kẽ hở: thay đổi tới file đúng vào khoảnh khắc giữa lần Zode xem file cuối cùng và lúc ghi sẽ bị ghi đè. Đóng một notebook bạn chưa sửa gì thì không bị hỏi gì.

Khi một tab khác đang có thay đổi chưa lưu trên cùng file, lưu notebook sẽ hỏi trước, còn tự động lưu thì chờ. **Overwrite Them** ghi notebook đè lên phần đó. **Discard Mine** bỏ thay đổi của chính notebook và hiện nội dung của tab kia; nội dung đó vẫn là chưa lưu ở tab kia. Nếu file trên đĩa cũng đã đổi, hộp hỏi nói rõ điều đó và nút đầu tiên là **Overwrite Both**.

Vài điều cần biết trước khi dùng:

- Các phím hoàn tác ở trên lấy lại cell đã xoá hoặc đã đổi kiểu, ở chế độ lệnh; trong cell thì chúng hoàn tác văn bản của cell. Hoàn tác việc đổi kiểu vẫn giữ những gì bạn đã gõ vào cell từ đó. Khi cell đã đổi kiểu đã được chạy, việc đổi kiểu không hoàn tác nữa, vì như vậy sẽ vứt mất lần chạy đó: phím chuyển sang thay đổi trước nó. Lấy lại được 50 thay đổi gần nhất. Nạp lại file thì quên những gì có thể hoàn tác, và cell bị xoá khi đang chạy sẽ trở lại mà không có phần còn lại của lần chạy đó.
- Khi bạn đã đổi notebook, lần lưu sẽ sắp lại thứ tự khoá trong JSON của file, bỏ các trường không thuộc định dạng notebook, và nâng notebook cũ (nbformat 3, và 4.0 tới 4.4) lên định dạng hiện tại. Vì vậy lần lưu đầu sau khi sửa có thể cho ra diff lớn.
- File chỉ-đọc mở thành notebook chỉ-đọc: không sửa, thêm, chuyển hay xoá cell được. Cell vẫn chạy được, và chạy xong thì notebook bị tính là đã đổi; lúc đó lưu sẽ đề nghị lưu thành bản sao. Bấm ổ khoá trên tab để cho phép sửa.
- Cell raw đổi được thành code hoặc Markdown, và chỉ hoàn tác mới đổi lại được.
- Kết quả dạng văn bản chỉ hiện những dòng cuối: mặc định 32 dòng, chỉnh bằng `repl.max_lines`. Lăn chuột trên nó để xem ngược lại tối đa 10.000 dòng trong 1 MiB cuối. Các nút cạnh kết quả sao chép toàn bộ văn bản, dài bao nhiêu cũng được, và mở nó trong một tab, không có màu và không có phần mà thanh tiến trình đã ghi đè hoặc xoá trên một dòng; các lần vẽ lại đưa con trỏ lên trên không được phát lại, nên mỗi bản nháp của chúng đều được giữ. Tab chứa những gì đã in ra tính tới lúc mở. Kết quả hiện là quá lớn, hoặc không được hiện, thì không có nút.
- Khi đang chạy, mỗi kết quả của cell giữ tối đa 8 MiB văn bản đã in. Vượt quá thì phần đầu bị bỏ, dưới dòng "The beginning of this output was dropped, as it is too long to keep.", và khi lưu chỉ ghi phần còn giữ.
- Những gì file notebook chứa được vẽ trong giới hạn, để một file lớn hoặc hỏng không làm Zode đứng hình. Những gì kernel gửi về khi bạn chạy cell vẫn hiện như trước, không bị giới hạn, trừ mức 8 MiB nêu trên. Khi lưu, mọi kết quả file đã có được ghi lại nguyên vẹn, dù có được hiện hay không.
  - Kết quả dạng văn bản dài hơn 1 MiB chỉ hiện phần cuối, dưới dòng "The beginning of this output is left out. It is kept in the file."
  - Kết quả quá lớn để vẽ ở dạng đầy đủ nhất sẽ hiện ở dạng gọn hơn, thường là văn bản thuần, dưới dòng "A richer form of this output is not shown. It is kept in the file." Đó là trường hợp của HTML có hơn khoảng 8.000 thẻ và ảnh có cạnh trên 16.384 pixel hoặc trên 128 MiB sau khi giải mã. Khi không dạng nào vừa, dòng hiện ra là "This output is too large to show. It is kept in the file."
  - Mỗi cell chỉ vẽ một lượng nhất định, sau đó một dòng cho biết còn bao nhiêu kết quả của cell chưa được hiện. Ước chừng một cell đủ chỗ cho khoảng một trăm kết quả văn bản đầy màn hình, một danh sách Markdown 2.500 mục, một bảng dữ liệu 10 cột và 590 dòng, hoặc 3.400 dòng của một cây JSON. Một bảng pandas 100 dòng và 20 cột thì vừa; bảng thứ hai cỡ đó trong cùng cell sẽ hiện dưới dạng văn bản.
  - Văn bản đã lưu giữ được màu và ký tự về đầu dòng của thanh tiến trình. Các chuỗi điều khiển terminal khác, như di chuyển con trỏ, xoá màn hình và đặt tiêu đề cửa sổ, bị bỏ đi.
  - Kết quả SVG không được vẽ khi notebook mở ra. Ở chỗ đó là một dòng ghi kích thước và nút **Draw SVG**, đặt trên dạng Markdown hoặc văn bản thuần của kết quả nếu có. SVG dài hơn 8 MiB không có nút và không bao giờ được vẽ. Một SVG có thể được viết để ngốn hết bộ nhớ hoặc làm sập bộ vẽ nó, nên Zode không xem vào SVG lấy từ file cho tới khi bạn yêu cầu: notebook người khác gửi cho bạn không thể đánh sập Zode chỉ vì được mở ra, hay sập lại mỗi lần Zode khởi động và mở lại các tab. `notebook: draw svg outputs` trong command palette vẽ mọi kết quả SVG của một notebook. Lựa chọn này không được nhớ, nên nút lại hiện khi mở file lần nữa. Kết quả có cả dạng PNG hoặc JPEG thì hiện dạng đó và không có nút, kể cả khi ảnh ấy hỏng hoặc quá lớn để hiện: khi đó SVG của nó cũng không được đưa ra.
  - SVG mà kernel gửi tới, cho notebook hay cho REPL, được vẽ ngay.
  - SVG được vẽ ở chế độ nền, từng cái một, và trong giới hạn. SVG bị từ chối được hiện ở dạng Markdown hoặc văn bản thuần của nó, nếu có, dưới một dòng nêu lý do: "The picture is not shown: …". Điều đó xảy ra với SVG dùng pattern, filter, mask, marker hoặc chữ chạy theo đường; SVG nêu tên file hay địa chỉ để nạp ảnh; SVG tự tham chiếu vòng tròn, đặt cùng một id cho hai phần tử, hoặc chứa tham chiếu không đọc được; SVG khai báo XML entity hoặc không cho biết kích thước; hay SVG có style sheet chứa chú thích, tham chiếu tới phần tử khác hoặc chọn phần tử theo phần tử lân cận. Nó cũng xảy ra với SVG tốn quá nhiều: dài hơn 8 MiB, lồng sâu hơn 128 phần tử, hơn 100.000 phần tử sau khi `use` đã sao chép chúng, canvas hoặc các lớp chiếm quá nhiều bộ nhớ, lượng tô vẽ vượt xa mức một biểu đồ cần, hoặc mất hơn 10 giây để vẽ. Mọi hình SVG đã vẽ và còn được giữ, dù đang trên màn hình hay không, dùng chung 512 MiB pixel. Các giới hạn này giảm cái giá của một SVG; chúng không làm cho SVG từ người bạn không tin trở nên an toàn để vẽ: SVG được viết có chủ đích vẫn có thể ngốn hết bộ nhớ hoặc làm bộ vẽ bận mãi, và trong lúc một cái đang được vẽ thì các cái khác phải chờ.
  - Ảnh GIF hoặc WebP động viết trong Markdown bằng địa chỉ `data:` chỉ hiện phần chữ thay thế (alt).
  - Cell Markdown quá lớn được hiện dưới dạng văn bản của nó, kèm một dòng ở trên. Khi bạn sửa nội dung cell đó, toàn bộ lại được vẽ thành Markdown. Markdown lồng sâu hơn 64 cấp thì luôn được hiện đúng như cách nó được viết.
- File không phải JSON notebook hợp lệ, ví dụ còn dấu xung đột merge, sẽ hiện lỗi thay vì các cell. Hãy sửa nó bằng trình soạn thảo khác.
- Tab notebook tự mở lại sau khi khởi động lại và đọc lại file của nó; tab có file không còn nữa hoặc không còn là notebook thì không mở lại. Thay đổi chưa lưu không được mang sang: Zode hỏi về chúng khi bạn đóng hoặc thoát.
- Đóng notebook, đóng cửa sổ của nó hoặc thoát Zode sẽ dừng kernel của notebook đó. Kernel trên Jupyter server hoặc máy SSH vẫn có thể còn chạy nếu Zode thoát đúng lúc kernel đang khởi động, hoặc server hay máy kia không trả lời kịp.
- Khi kernel chết, hoặc mất kết nối tới nó, các cell đang chạy dừng lại kèm thông báo. Biến của kernel đó mất hết: hãy chạy lại các cell để tạo lại. Có hai trường hợp trên máy SSH chưa nhận ra được: kernel chết trong khi kết nối tới máy đó vẫn còn, và trên macOS, Linux là kết nối tới máy đó bị mất trong lúc kernel đang chạy (bản thân project vẫn báo là mất kết nối). Các cell vẫn hiện là đang chạy cho tới khi bạn ngắt hoặc khởi động lại kernel.
- Trên máy SSH, lần chạy đầu chờ tối đa hai phút để kernel khởi động. Máy không có `ipykernel` báo ngay trong khoảng một giây, và thư mục làm việc không tồn tại trên máy đó được nêu rõ trong thông báo lỗi.
- Với Jupyter server, Zode từ chối một lệnh chuyển hướng khi khởi động hoặc xoá kernel (ví dụ sang trang đăng nhập) và mọi thông điệp lớn hơn 64 MiB. Thông điệp không đọc được sẽ kết thúc kernel đó kèm thông báo và xoá nó trên server. Server `https` được kiểm tra theo các chứng chỉ mà hệ thống tin cậy.

## Hướng dẫn theo từng ngôn ngữ

### Python {#python}

#### Môi trường global

<div class="warning">

Trên macOS, Python của hệ thống sẽ _không_ chạy được. Hãy cài [pyenv](https://github.com/pyenv/pyenv?tab=readme-ov-file#installation) hoặc dùng virtual environment.

</div>

Để Python hiện tại của bạn có sẵn một kernel, chạy:

```sh
pip install ipykernel
python -m ipykernel install --user
```

#### Môi trường Conda

```sh
source activate myenv
conda install ipykernel
python -m ipykernel install --user --name myenv --display-name "Python (myenv)"
```

#### Virtualenv với pip

```sh
source activate myenv
pip install ipykernel
python -m ipykernel install --user --name myenv --display-name "Python (myenv)"
```

### R (Ark Kernel) {#r-ark}

Cài [Ark](https://github.com/posit-dev/ark/releases) bằng cách tải bản phát hành cho hệ điều hành của bạn. Ví dụ với macOS, chỉ cần giải nén binary `ark` và đặt vào `/usr/local/bin`. Sau đó chạy:

```sh
ark --install
```

### R (Xeus Kernel) {#r-xeus}

- Cài [Xeus-R](https://github.com/jupyter-xeus/xeus-r)
- Cài extension R cho Zode (tìm `R` trong Zode Extensions)

<!--
TBD: Improve R REPL (Ark Kernel) instructions
-->

### TypeScript: Deno {#typescript-deno}

- [Cài Deno](https://docs.deno.com/runtime/manual/getting_started/installation/) rồi cài Deno jupyter kernel:

```sh
deno jupyter --install
```

<!--
TBD: Improve R REPL (Ark Kernel) instructions
-->

### Julia

- Tải và cài Julia từ [trang chính thức](https://julialang.org/downloads/).
- Cài extension Julia cho Zode (tìm `Julia` trong Zode Extensions)

<!--
TBD: Improve Julia REPL instructions
-->

### Scala

- [Cài Scala](https://www.scala-lang.org/download/) bằng `cs setup` (Coursier):
  - `brew install coursier/formulas/coursier && cs setup`
- REPL (Almond) [hướng dẫn thiết lập](https://almond.sh/docs/quick-start-install):
  - `brew install --cask temurin` (binary OpenJDK chính thức của Eclipse foundation)
  - `brew install coursier/formulas/coursier && cs setup`
  - `coursier launch --use-bootstrap almond -- --install`

## Đổi kernel dùng cho từng ngôn ngữ {#changing-kernels}

Zode tự phát hiện các kernel có sẵn và sắp xếp chúng trong bộ chọn kernel:

- **Recommended**: Môi trường Python khớp với toolchain đang hoạt động (nếu phát hiện được)
- **Python Environments**: Virtual environment (venv, virtualenv, Poetry, Pipenv, Conda, uv, v.v.)
- **Jupyter Kernels**: Các kernelspec Jupyter đã cài
- **Remote Servers**: Các Jupyter server từ xa đã kết nối

### Cài ipykernel

Môi trường Python vẫn hiện trong bộ chọn dù chưa cài ipykernel. Môi trường thiếu ipykernel bị làm mờ và gắn nhãn "ipykernel not installed." Khi bạn chọn một môi trường như vậy, Zode tự chạy `pip install ipykernel` trong môi trường đó và kích hoạt nó khi cài xong.

### Zode đề xuất kernel như thế nào

Khi bạn chạy code, Zode tự chọn kernel:

1. **Khớp toolchain đang hoạt động**: Nếu một môi trường Python khớp với toolchain đang hoạt động và có ipykernel, Zode dùng nó
2. **Môi trường Python đầu tiên có sẵn**: Nếu không, dùng môi trường Python đầu tiên có ipykernel
3. **Dự phòng theo ngôn ngữ**: Nếu không có môi trường Python nào sẵn sàng, Zode chọn Jupyter kernel khớp với ngôn ngữ của khối code

Bạn có thể ghi đè bằng cách tự chọn kernel trong bộ chọn.

### Đặt kernel mặc định

Để cấu hình kernel mặc định khác cho một ngôn ngữ, bạn có thể gán kernel cho bất kỳ ngôn ngữ nào được hỗ trợ trong `settings.json`:

```json [settings]
{
  "jupyter": {
    "kernel_selections": {
      "python": "conda-env",
      "typescript": "deno",
      "javascript": "deno",
      "r": "ark"
    }
  }
}
```

## Nhập liệu tương tác

Khi code cần người dùng nhập (như hàm `input()` của Python), REPL hiện ô nhập bên dưới kết quả của cell.

Gõ câu trả lời vào ô văn bản và nhấn `Enter` để gửi. Kernel nhận dữ liệu của bạn và chạy tiếp.

Với ô nhập mật khẩu, ký tự được che bằng dấu sao để bảo mật.

Nếu việc chạy bị ngắt khi ô nhập đang hoạt động, ô nhập tự xóa khi kernel trở về trạng thái rảnh.

## Gỡ lỗi kernelspec

Các kernel có sẵn hiện qua lệnh `repl: sessions`. Để làm mới danh sách kernel có thể chạy, dùng lệnh `repl: refresh kernelspecs`.

Nếu đã cài `jupyter`, bạn có thể chạy `jupyter kernelspec list` để xem các kernel có sẵn.

```sh
$ jupyter kernelspec list
Available kernels:
  ark                   /Users/z/Library/Jupyter/kernels/ark
  conda-base            /Users/z/Library/Jupyter/kernels/conda-base
  deno                  /Users/z/Library/Jupyter/kernels/deno
  python-chatlab-dev    /Users/z/Library/Jupyter/kernels/python-chatlab-dev
  python3               /Users/z/Library/Jupyter/kernels/python3
  ruby                  /Users/z/Library/Jupyter/kernels/ruby
  rust                  /Users/z/Library/Jupyter/kernels/rust
```

> Lưu ý: Zode cố gắng hết sức dùng `sys.prefix` và `CONDA_PREFIX` để tìm kernel trong các môi trường Python. Nếu muốn kiểm soát rõ ràng, chạy `python -m ipykernel install --user --name myenv --display-name "Python (myenv)"` để cài kernel trực tiếp khi đang ở trong môi trường đó.
