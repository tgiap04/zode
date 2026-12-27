use zed_extension_api::panels::{Button, Checkbox, Element, Event, TextField, TextStyle};
use zed_extension_api::{self as zed, ProjectStorage, Result};

const TASKS: &str = "tasks";
const DRAFT: &str = "draft";

struct PanelsExample;

impl zed::Extension for PanelsExample {
    fn new() -> Self {
        Self
    }

    fn draw_panel(
        &mut self,
        panel_id: String,
        event: Option<Event>,
        storage: &ProjectStorage,
    ) -> Result<Element> {
        match panel_id.as_str() {
            "todo" => draw_todo(event, storage),
            _ => Err(format!("there is no panel {panel_id}")),
        }
    }

    fn draw_file_view(
        &mut self,
        view_id: String,
        text: String,
        _event: Option<Event>,
        _storage: &ProjectStorage,
    ) -> Result<Element> {
        match view_id.as_str() {
            "tally" => draw_tally(&text),
            _ => Err(format!("there is no file view {view_id}")),
        }
    }
}

struct Task {
    title: String,
    done: bool,
}

/// Every call may be the first one, so what the panel shows is read from the
/// storage each time and never kept in the extension.
fn load_tasks(storage: &ProjectStorage) -> Result<Vec<Task>> {
    let Some(saved) = storage.get(TASKS) else {
        return Ok(Vec::new());
    };
    let tasks: Vec<(String, bool)> =
        serde_json::from_str(&saved).map_err(|error| format!("the saved tasks: {error}"))?;
    Ok(tasks
        .into_iter()
        .map(|(title, done)| Task { title, done })
        .collect())
}

fn save_tasks(tasks: &[Task], storage: &ProjectStorage) -> Result<()> {
    let tasks: Vec<_> = tasks.iter().map(|task| (&task.title, task.done)).collect();
    let saved = serde_json::to_string(&tasks).map_err(|error| error.to_string())?;
    storage.set(TASKS, &saved)
}

fn draw_todo(event: Option<Event>, storage: &ProjectStorage) -> Result<Element> {
    let mut tasks = load_tasks(storage)?;
    let mut draft = storage.get(DRAFT).unwrap_or_default();
    let mut add = false;
    match event {
        Some(Event::Changed(change)) if change.id == "title" => draft = change.value,
        Some(Event::Submitted(change)) if change.id == "title" => {
            draft = change.value;
            add = true;
        }
        Some(Event::Pressed(id)) if id == "add" => add = true,
        Some(Event::Pressed(id)) if id == "clear" => tasks.retain(|task| !task.done),
        Some(Event::Toggled(change)) => {
            let index = change
                .id
                .strip_prefix("task-")
                .and_then(|index| index.parse::<usize>().ok());
            if let Some(task) = index.and_then(|index| tasks.get_mut(index)) {
                task.done = change.checked;
            }
        }
        _ => {}
    }
    if add && !draft.trim().is_empty() {
        tasks.push(Task {
            title: draft.trim().to_string(),
            done: false,
        });
        draft.clear();
    }
    save_tasks(&tasks, storage)?;
    storage.set(DRAFT, &draft)?;

    let done = tasks.iter().filter(|task| task.done).count();
    let mut parts = vec![Element::row([
        TextField::new("title")
            .placeholder("What needs doing?")
            .value(draft)
            .into(),
        Button::new("add", "Add").primary().into(),
    ])];
    if tasks.is_empty() {
        parts.push(Element::styled_text("Nothing to do.", TextStyle::Muted));
        return Ok(Element::column(parts));
    }
    parts.push(Element::progress(
        Some(&format!("{done} of {} done", tasks.len())),
        Some(done as f32 / tasks.len() as f32),
    ));
    parts.extend(tasks.iter().enumerate().map(|(index, task)| {
        Checkbox::new(format!("task-{index}"), &task.title, task.done).into()
    }));
    parts.push(
        Button::new("clear", "Clear Done")
            .disabled(done == 0)
            .into(),
    );
    Ok(Element::column(parts))
}

fn draw_tally(text: &str) -> Result<Element> {
    let mut rows = Vec::new();
    let mut total = 0;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (name, count) = line
            .split_once(':')
            .ok_or_else(|| format!("line {} has no colon", index + 1))?;
        let count: i64 = count
            .trim()
            .parse()
            .map_err(|_| format!("line {} does not end in a number", index + 1))?;
        total += count;
        rows.push([name.trim().to_string(), count.to_string()]);
    }
    Ok(Element::column([
        Element::heading(format!("Total: {total}")),
        Element::table(["Name", "Count"], rows),
    ]))
}

zed::register_extension!(PanelsExample);
