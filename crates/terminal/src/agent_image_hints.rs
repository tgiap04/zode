//! Tells the agent CLIs that this terminal draws pictures: they decide by the
//! terminal's name before they ask what it can do, and do not know this one.

use collections::HashMap;
use gpui::App;

/// Claude Code reads it before it looks at the terminal's name.
const CLAUDE_CODE_IMAGES: &str = "CLAUDE_CODE_FORCE_TERMINAL_IMAGES";

/// Adds the hints to the environment a program is to be started with.
pub fn insert_agent_image_hints(env: &mut HashMap<String, String>, cx: &App) {
    hint_spawned_program(env, crate::inline_images_enabled(cx));
}

pub(crate) fn hint_spawned_program(env: &mut HashMap<String, String>, inline_images: bool) {
    add_agent_image_hints(env, inline_images, |name| std::env::var_os(name).is_some());
}

/// Adds the hints for a program that is started on another machine. It
/// inherits nothing from this process, so what this one was started with is
/// said to it as well.
pub fn insert_remote_agent_image_hints(env: &mut HashMap<String, String>, cx: &App) {
    let own = std::env::var(CLAUDE_CODE_IMAGES).ok();
    hint_remote_program(env, crate::inline_images_enabled(cx), own);
}

fn hint_remote_program(
    env: &mut HashMap<String, String>,
    inline_images: bool,
    own: Option<String>,
) {
    if !inline_images {
        return;
    }
    env.entry(CLAUDE_CODE_IMAGES.to_string())
        .or_insert_with(|| own.unwrap_or_else(|| "1".to_string()));
}

fn add_agent_image_hints(
    env: &mut HashMap<String, String>,
    inline_images: bool,
    is_inherited: impl Fn(&str) -> bool,
) {
    // What the program inherits is the user's own choice, and one of ours
    // would hide it.
    if !inline_images || is_inherited(CLAUDE_CODE_IMAGES) {
        return;
    }
    // Windows reads the names of variables without regard to case.
    let is_set = env.keys().any(|name| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(CLAUDE_CODE_IMAGES)
        } else {
            name == CLAUDE_CODE_IMAGES
        }
    });
    if !is_set {
        env.insert(CLAUDE_CODE_IMAGES.to_string(), "1".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hinted(
        set: &[(&str, &str)],
        inline_images: bool,
        inherited: &[&str],
    ) -> HashMap<String, String> {
        let mut env = set
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        add_agent_image_hints(&mut env, inline_images, |name| inherited.contains(&name));
        env
    }

    #[test]
    fn agents_are_told_of_pictures_and_of_nothing_that_names_another_terminal() {
        let env = hinted(&[], true, &[]);
        assert_eq!(env.get(CLAUDE_CODE_IMAGES).map(String::as_str), Some("1"));
        // Other programs take a kitty window id to mean they run in kitty.
        assert_eq!(env.keys().collect::<Vec<_>>(), [CLAUDE_CODE_IMAGES]);
    }

    #[test]
    fn nothing_is_said_while_pictures_are_off() {
        assert!(hinted(&[], false, &[]).is_empty());
        assert_eq!(hinted_remotely(&[], false, Some("1")), None);
    }

    fn hinted_remotely(
        set: &[(&str, &str)],
        inline_images: bool,
        own: Option<&str>,
    ) -> Option<String> {
        let mut env = set
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        hint_remote_program(&mut env, inline_images, own.map(str::to_string));
        assert!(env.len() <= 1, "{env:?}");
        env.remove(CLAUDE_CODE_IMAGES)
    }

    #[test]
    fn a_program_on_another_machine_is_told_what_this_one_was() {
        assert_eq!(hinted_remotely(&[], true, None).as_deref(), Some("1"));
        // It inherits nothing from this process, so saying nothing would leave
        // it to decide by the terminal's name.
        assert_eq!(hinted_remotely(&[], true, Some("1")).as_deref(), Some("1"));
        assert_eq!(hinted_remotely(&[], true, Some("0")).as_deref(), Some("0"));
        // What the user set for their terminals comes first.
        let set = [(CLAUDE_CODE_IMAGES, "0")];
        assert_eq!(hinted_remotely(&set, true, Some("1")).as_deref(), Some("0"));
    }

    #[test]
    fn what_the_user_or_the_environment_set_is_left_as_it_is() {
        let env = hinted(&[(CLAUDE_CODE_IMAGES, "0")], true, &[]);
        assert_eq!(env.get(CLAUDE_CODE_IMAGES).map(String::as_str), Some("0"));
        // Set where the program inherits it from: one of ours would hide it.
        assert!(hinted(&[], true, &[CLAUDE_CODE_IMAGES]).is_empty());
    }
}
