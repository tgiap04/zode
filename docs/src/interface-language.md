---
title: Interface Language - Zode
description: "Choose the language of Zode's menus, panels, dialogs and settings, and add a new one."
---

# Interface Language

Zode's own texts are in English and Vietnamese: menus, panels, dialogs, notifications, the names and descriptions of settings, and the commands of the command palette.

## Choose the Language {#choose}

Open the Settings Editor with {#kb zode::OpenSettings} and set **Interface Language** under **General**, or add this to your settings file:

```json [settings]
{
  "ui_language": "vi"
}
```

| Value      | Language                                                                               |
| ---------- | -------------------------------------------------------------------------------------- |
| `"system"` | The language of your operating system, or English when Zode does not have it (default) |
| `"en"`     | English                                                                                |
| `"vi"`     | Vietnamese                                                                             |

The change applies at once, without a restart. On macOS the menus at the top of the screen follow it too.

## What Stays in English {#english}

- A text without a translation yet shows in English.
- Commands, notifications and views meant for people who work on Zode, such as the element inspector and the component previews.
- The names of the modes that [Vim mode](./vim.md) shows, such as `INSERT`, and the console of `zode --serve`.
- Names that you type or that other programs read: setting keys, action names in your keymap, logs, and what Zode sends to agents and services.
- What comes from elsewhere: file and branch names, issues, and the messages of agents, Git and extensions.

The [command palette](./command-palette.md) and the search box of the Settings Editor find an entry by its translated name and by its English one, so an English instruction still leads you to the right place.

## Add a Language {#add}

Each language is one file in [`assets/languages`](https://github.com/tgiap04/zode/tree/develop/assets/languages), named after its code: `vi.json` for Vietnamese. To add one, copy `vi.json` to a file with the new code and replace the translations. It appears in the settings after the next build; no code changes.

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

- `name` is the language in its own words, as the settings show it.
- `texts` goes from the English text to its translation. Keep each `{placeholder}` as it is; you may move it within the sentence.
- `plurals` goes from the English form for many. Give one text when the language has no plural forms, or one for each form.
- `plural_rule` tells which form a number takes:

| Rule           | Forms                                                                   |
| -------------- | ----------------------------------------------------------------------- |
| `same`         | One form for every number, as in Vietnamese or Japanese                 |
| `one`          | `one` for 1, `other` for the rest, as in English or German              |
| `zero_and_one` | `one` for 0 and 1, `other` for the rest, as in French                   |
| `slavic`       | `one`, `few` and `other` by the last digits, as in Russian or Ukrainian |

- `commands` goes from the name in the command palette to its translation.
- `contexts` is only needed when one English text needs two translations.

Then list what is missing, no longer used, or has other placeholders than the English text:

```sh
script/check-translations fr
```

A language does not have to be complete: what is missing shows in English.
