use crate::file_upload_name::sanitize_name;

#[test]
fn a_name_keeps_only_its_last_component() {
    assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_name("C:\\Users\\ada\\photo.png"), "photo.png");
    assert_eq!(sanitize_name("dir/"), "upload");
}

#[test]
fn only_letters_digits_dots_dashes_and_underscores_are_kept() {
    assert_eq!(sanitize_name("my_photo-1.png"), "my_photo-1.png");
    assert_eq!(sanitize_name("Ảnh chụp 1.jpg"), "Ảnh-chụp-1.jpg");
    assert_eq!(sanitize_name("写真.png"), "写真.png");
    assert_eq!(sanitize_name("12:30.txt"), "12-30.txt");
    assert_eq!(sanitize_name("a*b?c\"d<e>f|g.txt"), "a-b-c-d-e-f-g.txt");
}

#[test]
fn shell_syntax_cannot_survive() {
    for (raw, expected) in [
        ("$(id).png", "id-.png"),
        ("`curl${IFS}evil.sh`.png", "curl-IFS-evil.sh-.png"),
        ("a;reboot;.png", "a-reboot-.png"),
        ("it's & {x}!.txt", "it-s-x-.txt"),
        ("~/x'y\".md", "x-y-.md"),
    ] {
        let cleaned = sanitize_name(raw);
        assert_eq!(cleaned, expected, "{raw}");
        assert!(
            cleaned
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')),
            "{cleaned}"
        );
    }
}

#[test]
fn invisible_and_direction_characters_become_dashes() {
    assert_eq!(sanitize_name("invoice\u{202E}gnp.exe"), "invoice-gnp.exe");
    assert_eq!(sanitize_name("a\u{200B}b\u{FEFF}c.txt"), "a-b-c.txt");
    assert_eq!(sanitize_name("x\u{2066}y\u{2069}.txt"), "x-y-.txt");
    // A fullwidth slash or quote is punctuation, not a letter.
    assert_eq!(sanitize_name("a\u{FF0F}b\u{FF02}.txt"), "a-b-.txt");
}

#[test]
fn control_characters_and_whitespace_become_single_dashes() {
    assert_eq!(sanitize_name("a\u{0}b\u{7}c\u{1b}.txt"), "a-b-c-.txt");
    assert_eq!(sanitize_name("tab\there\nnew.txt"), "tab-here-new.txt");
    assert_eq!(
        sanitize_name("my  photo\u{a0}\u{a0}1.png"),
        "my-photo-1.png"
    );
    assert_eq!(sanitize_name("a---b.txt"), "a-b.txt");
}

#[test]
fn leading_dots_and_dashes_and_trailing_dots_and_dashes_are_stripped() {
    assert_eq!(sanitize_name(".bashrc"), "bashrc");
    assert_eq!(sanitize_name("...hidden.txt"), "hidden.txt");
    assert_eq!(sanitize_name("--rf"), "rf");
    assert_eq!(sanitize_name("-.-x"), "x");
    assert_eq!(sanitize_name("notes.txt. . ."), "notes.txt");
    assert_eq!(sanitize_name("report-"), "report");
    assert_eq!(sanitize_name(".."), "upload");
    assert_eq!(sanitize_name("."), "upload");
}

#[test]
fn a_name_with_nothing_left_is_called_upload() {
    assert_eq!(sanitize_name(""), "upload");
    assert_eq!(sanitize_name("\u{1}\u{2}"), "upload");
    assert_eq!(sanitize_name("::"), "upload");
    assert_eq!(sanitize_name("*?<>|"), "upload");
}

#[test]
fn a_name_is_cut_to_a_hundred_bytes_on_a_character_boundary_keeping_its_extension() {
    let long = format!("{}.png", "a".repeat(300));
    let cut = sanitize_name(&long);
    assert_eq!(cut.len(), 100);
    assert!(cut.ends_with(".png") && cut.starts_with("aaaa"), "{cut}");

    let exactly = format!("{}.png", "b".repeat(96));
    assert_eq!(sanitize_name(&exactly), exactly);

    assert_eq!(sanitize_name(&"c".repeat(150)), "c".repeat(100));

    // Fewer than 100 characters, more than 100 bytes.
    let short_but_wide = format!("{}.txt", "é".repeat(60));
    let cut = sanitize_name(&short_but_wide);
    assert_eq!(cut, format!("{}.txt", "é".repeat(48)));

    // Two bytes a character: never more than 100 bytes, never half of one.
    let wide = format!("{}.txt", "é".repeat(200));
    let cut = sanitize_name(&wide);
    assert!(cut.len() <= 100 && cut.len() >= 99, "{}", cut.len());
    assert!(cut.ends_with(".txt"));

    // Four bytes a character, as most emoji are not letters: CJK instead.
    let cjk = format!("{}.jpeg", "写".repeat(100));
    let cut = sanitize_name(&cjk);
    assert!(cut.len() <= 100, "{}", cut.len());
    assert!(cut.ends_with(".jpeg"));
}

#[test]
fn an_extension_over_sixteen_bytes_is_not_kept_apart() {
    let name = format!("a.{}", "x".repeat(200));
    let cut = sanitize_name(&name);
    assert_eq!(cut.len(), 100);
    assert!(cut.starts_with("a.x"));

    let sixteen = format!("{}.{}", "s".repeat(200), "e".repeat(15));
    let cut = sanitize_name(&sixteen);
    assert_eq!(cut.len(), 100);
    assert!(cut.ends_with(&format!(".{}", "e".repeat(15))), "{cut}");

    let seventeen = format!("{}.{}", "s".repeat(200), "e".repeat(16));
    let cut = sanitize_name(&seventeen);
    assert_eq!(cut, "s".repeat(100));
}

#[test]
fn a_cut_that_ends_on_a_dot_or_dash_loses_it() {
    let name = format!("{}.{}", "d".repeat(99), "x".repeat(40));
    assert_eq!(sanitize_name(&name), "d".repeat(99));
    let name = format!("{}-{}", "d".repeat(99), "x".repeat(40));
    assert_eq!(sanitize_name(&name), "d".repeat(99));
}

#[test]
fn a_windows_device_name_is_prefixed_so_it_names_a_file() {
    for (raw, expected) in [
        ("CON", "_CON"),
        ("con.txt", "_con.txt"),
        ("Lpt9.tar.gz", "_Lpt9.tar.gz"),
        ("nul", "_nul"),
        ("../aux.png", "_aux.png"),
        ("Prn.", "_Prn"),
        ("com1.log", "_com1.log"),
        ("COM0.txt", "_COM0.txt"),
        ("lpt0", "_lpt0"),
        ("COM¹.txt", "_COM¹.txt"),
        ("lpt³", "_lpt³"),
        ("nul.......", "_nul"),
    ] {
        assert_eq!(sanitize_name(raw), expected, "{raw}");
    }
    for ordinary in [
        "COM10",
        "LPT",
        "console.txt",
        "auxiliary.md",
        "my-con.txt",
        "CONIN",
    ] {
        assert_eq!(sanitize_name(ordinary), ordinary);
    }
}

#[test]
fn the_device_name_check_sees_the_name_as_cut() {
    // The extension is too long to keep apart, so the cut name starts with a
    // device name and an ordinary-looking tail.
    let name = format!("com1.{}", "x".repeat(200));
    let cut = sanitize_name(&name);
    assert!(cut.starts_with("_com1.x"), "{cut}");
    assert_eq!(cut.len(), 100);
}
