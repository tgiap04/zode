//! The mapping from file names and folder names to the icons of the built-in set.
//!
//! The artwork lives in `assets/icons/file_icons/zode/<appearance>/<key>.svg`, one
//! file per key and appearance, with the tint baked into the stroke: the icons are
//! drawn in their own colours, so the theme's text colour never reaches them.
//!
//! Every name below is lowercase, one canonical spelling per association:
//! `FileIcons::get_icon` lowercases the real file name before looking it up, so
//! `README` and `Readme` both find `readme`. A folder row also owns the key
//! `<key>_open`, its open state.

use collections::HashMap;

use crate::Appearance;

/// Where the embedded icons live. Paths under it are drawn in their own colours.
pub const FILE_ICON_PREFIX: &str = "icons/file_icons/zode/";

/// `(key, file names, suffixes)`. A file name is matched whole and wins over a
/// suffix; the longest suffix wins (`test.ts` over `ts`).
pub(crate) const FILE_ICONS: &[(&str, &[&str], &[&str])] = &[
    ("default", &[], &[]),
    ("text", &[], &["txt"]),
    ("log", &[], &["log"]),
    ("markdown", &[], &["md", "markdown"]),
    ("mdx", &[], &["mdx"]),
    ("readme", &["readme", "readme.md", "readme.txt"], &[]),
    ("agents", &["agents.md"], &[]),
    (
        "license",
        &["license", "license.md", "license.txt", "licence", "copying"],
        &[],
    ),
    ("rust", &[], &["rs"]),
    ("cargo_toml", &["cargo.toml"], &[]),
    ("typescript", &[], &["ts", "mts", "cts"]),
    ("tsx", &[], &["tsx"]),
    ("javascript", &[], &["js", "mjs", "cjs"]),
    ("jsx", &[], &["jsx"]),
    ("json", &[], &["json", "jsonc", "json5"]),
    ("package_json", &["package.json"], &[]),
    ("node_version", &[".nvmrc", ".node-version"], &[]),
    ("html", &[], &["html", "htm"]),
    ("css", &[], &["css"]),
    ("scss", &[], &["scss", "sass", "less"]),
    ("vue", &[], &["vue"]),
    ("svelte", &[], &["svelte"]),
    ("python", &[], &["py", "pyi", "pyw"]),
    ("go", &["go.mod"], &["go"]),
    ("java", &[], &["java"]),
    ("kotlin", &[], &["kt", "kts"]),
    ("swift", &[], &["swift"]),
    ("c", &[], &["c"]),
    ("cpp", &[], &["cpp", "cc", "cxx"]),
    ("header", &[], &["h", "hpp", "hh", "hxx"]),
    ("csharp", &[], &["cs", "csx"]),
    ("ruby", &["gemfile", "rakefile"], &["rb", "rake", "gemspec"]),
    ("php", &[], &["php"]),
    (
        "shell",
        &[".bashrc", ".zshrc"],
        &["sh", "bash", "zsh", "fish"],
    ),
    ("yaml", &[], &["yml", "yaml"]),
    ("toml", &[], &["toml"]),
    ("xml", &[], &["xml", "plist", "xsl"]),
    ("sql", &[], &["sql"]),
    ("graphql", &[], &["graphql", "gql"]),
    (
        "dockerfile",
        &[
            "dockerfile",
            ".dockerignore",
            "docker-compose.yml",
            "docker-compose.yaml",
            "compose.yml",
            "compose.yaml",
        ],
        &["dockerfile"],
    ),
    ("makefile", &["makefile", "gnumakefile"], &["mk"]),
    (
        "lock",
        &[
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "cargo.lock",
            "bun.lockb",
        ],
        &["lock"],
    ),
    (
        "env",
        &[
            ".env",
            ".env.local",
            ".env.example",
            ".env.development",
            ".env.production",
        ],
        &["env"],
    ),
    (
        "git",
        &[".gitignore", ".gitattributes", ".gitmodules", ".gitkeep"],
        &[],
    ),
    (
        "image",
        &[],
        &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif"],
    ),
    ("svg", &[], &["svg"]),
    ("video", &[], &["mp4", "mov", "webm", "mkv", "avi"]),
    ("audio", &[], &["mp3", "wav", "ogg", "flac", "m4a"]),
    ("font", &[], &["ttf", "otf", "woff", "woff2"]),
    ("pdf", &[], &["pdf"]),
    (
        "archive",
        &[],
        &["zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar"],
    ),
    ("csv", &[], &["csv", "tsv"]),
    (
        "binary",
        &[],
        &["exe", "dll", "so", "dylib", "bin", "o", "a", "wasm"],
    ),
    (
        "test",
        &[],
        &[
            "test.ts", "test.tsx", "test.js", "test.jsx", "test.mjs", "spec.ts", "spec.tsx",
            "spec.js", "spec.jsx",
        ],
    ),
    (
        "config",
        &[
            ".editorconfig",
            ".prettierrc",
            ".prettierrc.json",
            ".prettierrc.yaml",
            ".eslintrc",
            ".eslintrc.json",
            ".eslintrc.js",
            ".eslintrc.cjs",
            "eslint.config.js",
            "eslint.config.mjs",
            "prettier.config.js",
            ".babelrc",
            "tsconfig.json",
            "jsconfig.json",
        ],
        &["ini", "cfg", "conf"],
    ),
    ("terraform", &[], &["tf", "tfvars", "hcl"]),
    ("lua", &[], &["lua"]),
    ("dart", &[], &["dart"]),
    ("elixir", &[], &["ex", "exs"]),
    ("zig", &[], &["zig"]),
    ("nix", &[], &["nix"]),
    ("proto", &[], &["proto"]),
    ("prisma", &[], &["prisma"]),
    ("notebook", &[], &["ipynb"]),
];

/// `(key, folder names)`. The row without names is the generic folder.
pub(crate) const FOLDER_ICONS: &[(&str, &[&str])] = &[
    ("folder", &[]),
    ("folder_src", &["src", "source", "lib"]),
    ("folder_docs", &["docs", "doc", "documentation"]),
    (
        "folder_tests",
        &["test", "tests", "__tests__", "spec", "specs", "e2e"],
    ),
    ("folder_node_modules", &["node_modules"]),
    ("folder_git", &[".git", ".github", ".gitlab"]),
    (
        "folder_assets",
        &[
            "assets", "images", "img", "public", "static", "media", "icons", "fonts",
        ],
    ),
    (
        "folder_config",
        &["config", "configs", ".config", ".vscode"],
    ),
    ("folder_scripts", &["scripts", "script", "bin", "tools"]),
    ("folder_docker", &["docker", ".docker"]),
    ("folder_backend", &["backend", "server", "api"]),
    ("folder_frontend", &["frontend", "client", "web", "ui"]),
    (
        "folder_dist",
        &["dist", "build", "target", "out", "release"],
    ),
];

fn appearance_directory(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Dark => "dark",
        Appearance::Light => "light",
    }
}

/// The path of the icon `key` in the set made for `appearance`.
pub(crate) fn icon_path(appearance: Appearance, key: &str) -> String {
    format!(
        "{FILE_ICON_PREFIX}{}/{key}.svg",
        appearance_directory(appearance)
    )
}

pub(crate) fn file_stems() -> HashMap<String, String> {
    FILE_ICONS
        .iter()
        .flat_map(|(key, stems, _)| {
            stems
                .iter()
                .map(move |stem| (stem.to_string(), key.to_string()))
        })
        .collect()
}

pub(crate) fn file_suffixes() -> HashMap<String, String> {
    FILE_ICONS
        .iter()
        .flat_map(|(key, _, suffixes)| {
            suffixes
                .iter()
                .map(move |suffix| (suffix.to_string(), key.to_string()))
        })
        .collect()
}

/// Every icon key of the set, open folders included.
pub(crate) fn icon_keys() -> impl Iterator<Item = String> {
    let files = FILE_ICONS.iter().map(|(key, ..)| key.to_string());
    let folders = FOLDER_ICONS
        .iter()
        .flat_map(|(key, _)| [key.to_string(), open_key(key)]);
    files.chain(folders)
}

pub(crate) fn open_key(key: &str) -> String {
    format!("{key}_open")
}

/// The folders that have an icon of their own: name to `(closed key, open key)`.
pub(crate) fn named_folders() -> impl Iterator<Item = (String, (String, String))> {
    FOLDER_ICONS.iter().flat_map(|(key, names)| {
        names
            .iter()
            .map(move |name| (name.to_string(), (key.to_string(), open_key(key))))
    })
}
