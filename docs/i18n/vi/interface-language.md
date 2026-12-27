---
title: Interface Language - Zode
description: "Choose the language of Zode's menus, panels, dialogs and settings, and add a new one."
---

# Ngôn ngữ giao diện

Chữ của Zode có tiếng Anh và tiếng Việt: menu, bảng, hộp thoại, thông báo, tên và mô tả của cài đặt, và các lệnh trong bảng lệnh.

## Chọn ngôn ngữ {#choose}

Mở Settings Editor bằng {#kb zode::OpenSettings} rồi đặt **Interface Language** (Ngôn ngữ giao diện) trong mục **General** (Chung), hoặc thêm vào file cài đặt:

```json [settings]
{
  "ui_language": "vi"
}
```

| Giá trị    | Ngôn ngữ                                                                          |
| ---------- | --------------------------------------------------------------------------------- |
| `"system"` | Ngôn ngữ của hệ điều hành, hoặc tiếng Anh khi Zode chưa có ngôn ngữ đó (mặc định) |
| `"en"`     | Tiếng Anh                                                                         |
| `"vi"`     | Tiếng Việt                                                                        |

Thay đổi có hiệu lực ngay, không cần khởi động lại. Trên macOS, menu ở đầu màn hình cũng đổi theo.

## Những gì vẫn là tiếng Anh {#english}

- Chữ chưa có bản dịch thì hiện bằng tiếng Anh.
- Các lệnh, thông báo và màn hình dành cho người phát triển Zode, chẳng hạn trình xem phần tử giao diện và bản xem trước các thành phần.
- Tên các chế độ mà [chế độ Vim](./vim.md) hiện ra, chẳng hạn `INSERT`, và những gì `zode --serve` in ra terminal.
- Những tên bạn phải gõ hoặc chương trình khác phải đọc: khoá cài đặt, tên action trong file phím tắt, log, và những gì Zode gửi cho agent và dịch vụ.
- Những gì đến từ nơi khác: tên file và tên nhánh, issue, và thông điệp của agent, Git hay extension.

[Bảng lệnh](./command-palette.md) và ô tìm trong Settings Editor tìm được cả bằng tên đã dịch lẫn tên tiếng Anh, nên làm theo hướng dẫn tiếng Anh vẫn tới đúng chỗ.

## Thêm một ngôn ngữ {#add}

Mỗi ngôn ngữ là một file trong [`assets/languages`](https://github.com/tgiap04/zode/tree/develop/assets/languages), đặt tên theo mã ngôn ngữ: `vi.json` là tiếng Việt. Để thêm ngôn ngữ, chép `vi.json` thành file mang mã mới rồi thay các bản dịch. Ngôn ngữ đó có trong cài đặt từ lần build sau, không phải sửa code.

```json
{
  "name": "Français",
  "plural_rule": "zero_and_one",
  "texts": {
    "Cancel": "Annuler",
    "Delete {name}?": "Supprimer {name} ?"
  },
  "plurals": {
    "{count} files": {
      "one": "{count} fichier",
      "other": "{count} fichiers"
    }
  },
  "commands": {
    "editor: copy": "éditeur : copier"
  }
}
```

- `name` là tên ngôn ngữ viết bằng chính ngôn ngữ đó, như sẽ hiện trong cài đặt.
- `texts` đi từ chữ tiếng Anh sang bản dịch. Giữ nguyên từng `{placeholder}`; bạn được đổi vị trí của nó trong câu.
- `plurals` đi từ dạng số nhiều của tiếng Anh. Ghi một chuỗi nếu ngôn ngữ không chia số nhiều, hoặc một chuỗi cho mỗi dạng.
- `plural_rule` cho biết con số nào dùng dạng nào:

| Quy tắc        | Các dạng                                                                      |
| -------------- | ----------------------------------------------------------------------------- |
| `same`         | Một dạng cho mọi số, như tiếng Việt hay tiếng Nhật                            |
| `one`          | `one` cho số 1, `other` cho phần còn lại, như tiếng Anh hay tiếng Đức         |
| `zero_and_one` | `one` cho 0 và 1, `other` cho phần còn lại, như tiếng Pháp                    |
| `slavic`       | `one`, `few` và `other` theo các chữ số cuối, như tiếng Nga hay tiếng Ukraina |

- `commands` đi từ tên trong bảng lệnh sang bản dịch.
- `contexts` chỉ cần khi một chữ tiếng Anh phải có hai cách dịch.

Sau đó liệt kê những gì còn thiếu, không còn dùng, hoặc có placeholder khác với chữ tiếng Anh:

```sh
script/check-translations fr
```

Không cần dịch đủ: phần còn thiếu sẽ hiện bằng tiếng Anh.
