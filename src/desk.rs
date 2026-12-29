//! Notes and to-dos: small lists kept in `%APPDATA%\iNotch` as JSON.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, Timer, VecModel};

use crate::config;
use crate::notch::Event;
use crate::system;
use crate::{AppWindow, NoteItem, Notes, TodoItem, Todos};

pub const MAX_NOTES: usize = 5;
pub const MAX_TODOS: usize = 50;
const NOTES_FILE: &str = "notes.json";
const TODOS_FILE: &str = "todos.json";
/// Typing saves this long after the last keystroke.
const SAVE_DELAY: Duration = Duration::from_millis(800);
const MAX_TODO_LEN: usize = 300;

#[derive(Serialize, Deserialize, Clone)]
struct Note {
    id: i32,
    text: String,
    /// Unix seconds of the last edit.
    updated: i64,
}

impl Note {
    fn item(&self) -> NoteItem {
        let title = self
            .text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("New Note");
        let title: String = title.chars().take(80).collect();
        NoteItem {
            id: self.id,
            title: title.into(),
            detail: system::short_date(self.updated).into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Todo {
    id: i32,
    text: String,
    done: bool,
}

impl Todo {
    fn item(&self) -> TodoItem {
        TodoItem {
            id: self.id,
            text: self.text.as_str().into(),
            done: self.done,
        }
    }
}

pub struct Desk {
    ui: slint::Weak<AppWindow>,
    notes: RefCell<Vec<Note>>,
    todos: RefCell<Vec<Todo>>,
    notes_model: Rc<VecModel<NoteItem>>,
    todos_model: Rc<VecModel<TodoItem>>,
    current: Cell<i32>,
    next_id: Cell<i32>,
    save_timer: Timer,
}

impl Desk {
    pub fn start(app: &AppWindow) -> Rc<Desk> {
        let notes: Vec<Note> = config::read_json(NOTES_FILE);
        let todos: Vec<Todo> = config::read_json(TODOS_FILE);
        let next_id = notes
            .iter()
            .map(|n| n.id)
            .chain(todos.iter().map(|t| t.id))
            .max()
            .unwrap_or(0)
            + 1;
        let desk = Rc::new(Desk {
            ui: app.as_weak(),
            notes_model: Rc::new(VecModel::from(notes.iter().map(Note::item).collect::<Vec<_>>())),
            todos_model: Rc::new(VecModel::from(todos.iter().map(Todo::item).collect::<Vec<_>>())),
            current: Cell::new(notes.first().map_or(0, |n| n.id)),
            notes: RefCell::new(notes),
            todos: RefCell::new(todos),
            next_id: Cell::new(next_id),
            save_timer: Timer::default(),
        });
        app.global::<Notes>().set_items(ModelRc::from(desk.notes_model.clone()));
        app.global::<Todos>().set_items(ModelRc::from(desk.todos_model.clone()));
        desk.wire(app);
        desk.show_current();
        desk.refresh_todo_counts();
        desk
    }

    fn wire(self: &Rc<Self>, app: &AppWindow) {
        let notes = app.global::<Notes>();
        let weak = Rc::downgrade(self);
        macro_rules! on {
            ($global:ident . $setter:ident, |$desk:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
                let weak = weak.clone();
                $global.$setter(move |$($arg: $ty),*| {
                    if let Some($desk) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(notes.on_select, |d, id: i32| d.select(id));
        on!(notes.on_add, |d| d.add_note());
        on!(notes.on_edited, |d, text: slint::SharedString| d.edit_note(&text));
        on!(notes.on_delete, |d, id: i32| d.delete_note(id));

        let todos = app.global::<Todos>();
        on!(todos.on_add, |d, text: slint::SharedString| d.add_todo(&text));
        on!(todos.on_toggle, |d, id: i32| d.toggle_todo(id));
        on!(todos.on_delete, |d, id: i32| d.delete_todo(id));
        on!(todos.on_clear_done, |d| d.clear_done());
    }

    pub fn on_event(&self, event: Event) {
        if let Event::Closed = event {
            // Empty notes are not worth keeping.
            let before = self.notes.borrow().len();
            self.notes.borrow_mut().retain(|n| !n.text.trim().is_empty());
            if self.notes.borrow().len() != before {
                self.rebuild_notes();
                if !self.notes.borrow().iter().any(|n| n.id == self.current.get()) {
                    self.current.set(self.notes.borrow().first().map_or(0, |n| n.id));
                }
                self.show_current();
            }
            self.save_now();
        }
    }

    fn id(&self) -> i32 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    // --- Notes -----------------------------------------------------------

    fn show_current(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let notes = self.notes.borrow();
        let note = notes.iter().find(|n| n.id == self.current.get());
        let g = ui.global::<Notes>();
        g.set_current(self.current.get());
        g.set_text(note.map(|n| n.text.as_str()).unwrap_or("").into());
        g.set_current_detail(note.map(|n| edited_label(n.updated)).unwrap_or_default().into());
        g.set_can_add(notes.len() < MAX_NOTES);
    }

    fn rebuild_notes(&self) {
        let items: Vec<NoteItem> = self.notes.borrow().iter().map(Note::item).collect();
        self.notes_model.set_vec(items);
    }

    fn select(&self, id: i32) {
        self.current.set(id);
        self.show_current();
    }

    fn add_note(&self) {
        if self.notes.borrow().len() >= MAX_NOTES {
            return;
        }
        // Reuse an empty note instead of piling them up.
        let empty = self
            .notes
            .borrow()
            .iter()
            .find(|n| n.text.trim().is_empty())
            .map(|n| n.id);
        let id = empty.unwrap_or_else(|| {
            let note = Note {
                id: self.id(),
                text: String::new(),
                updated: system::unix_now(),
            };
            let id = note.id;
            self.notes.borrow_mut().insert(0, note);
            self.rebuild_notes();
            id
        });
        self.select(id);
    }

    fn edit_note(&self, text: &str) {
        let index = self.notes.borrow().iter().position(|n| n.id == self.current.get());
        let Some(index) = index else { return };
        let item = {
            let mut notes = self.notes.borrow_mut();
            let note = &mut notes[index];
            note.text = text.to_string();
            note.updated = system::unix_now();
            note.item()
        };
        if self
            .notes_model
            .row_data(index)
            .is_none_or(|old| old.title != item.title || old.detail != item.detail)
        {
            self.notes_model.set_row_data(index, item);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Notes>()
                .set_current_detail(edited_label(system::unix_now()).into());
        }
        self.save_later();
    }

    fn delete_note(&self, id: i32) {
        let index = self.notes.borrow().iter().position(|n| n.id == id);
        let Some(index) = index else { return };
        self.notes.borrow_mut().remove(index);
        self.notes_model.remove(index);
        let notes = self.notes.borrow();
        let next = notes.get(index).or_else(|| notes.last()).map_or(0, |n| n.id);
        drop(notes);
        self.current.set(next);
        self.show_current();
        self.save_now();
    }

    // --- To-dos ----------------------------------------------------------

    fn refresh_todo_counts(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let todos = self.todos.borrow();
        let g = ui.global::<Todos>();
        g.set_done_count(todos.iter().filter(|t| t.done).count() as i32);
        g.set_can_add(todos.len() < MAX_TODOS);
    }

    fn add_todo(&self, text: &str) {
        let text: String = text.trim().chars().take(MAX_TODO_LEN).collect();
        if text.is_empty() || self.todos.borrow().len() >= MAX_TODOS {
            return;
        }
        let todo = Todo {
            id: self.id(),
            text,
            done: false,
        };
        self.todos_model.push(todo.item());
        self.todos.borrow_mut().push(todo);
        self.todos_changed();
    }

    /// Done to-dos move to the end of the list; one marked undone again goes
    /// back to the end of the open ones.
    fn toggle_todo(&self, id: i32) {
        let index = self.todos.borrow().iter().position(|t| t.id == id);
        let Some(index) = index else { return };
        {
            let mut todos = self.todos.borrow_mut();
            let at = toggle_and_move(&mut todos, index);
            self.todos_model.remove(index);
            self.todos_model.insert(at, todos[at].item());
        }
        self.todos_changed();
    }

    fn delete_todo(&self, id: i32) {
        let index = self.todos.borrow().iter().position(|t| t.id == id);
        let Some(index) = index else { return };
        self.todos.borrow_mut().remove(index);
        self.todos_model.remove(index);
        self.todos_changed();
    }

    fn clear_done(&self) {
        self.todos.borrow_mut().retain(|t| !t.done);
        self.todos_model
            .set_vec(self.todos.borrow().iter().map(Todo::item).collect::<Vec<_>>());
        self.todos_changed();
    }

    fn todos_changed(&self) {
        self.refresh_todo_counts();
        config::write_json(TODOS_FILE, &*self.todos.borrow());
    }

    // --- Saving ----------------------------------------------------------

    fn save_later(&self) {
        let notes = self.notes.borrow().clone();
        self.save_timer
            .start(slint::TimerMode::SingleShot, SAVE_DELAY, move || {
                config::write_json(NOTES_FILE, &notes);
            });
    }

    fn save_now(&self) {
        self.save_timer.stop();
        config::write_json(NOTES_FILE, &*self.notes.borrow());
    }
}

fn edited_label(updated: i64) -> String {
    let when = system::short_date(updated);
    match when.as_str() {
        w if w.contains(':') => format!("Edited today at {w}"),
        "Yesterday" => "Edited yesterday".into(),
        w => format!("Edited {w}"),
    }
}

/// Flips a to-do and moves it: done ones to the end, reopened ones to the end
/// of the open ones. Returns its new index.
fn toggle_and_move(todos: &mut Vec<Todo>, index: usize) -> usize {
    let mut todo = todos.remove(index);
    todo.done = !todo.done;
    let at = if todo.done {
        todos.len()
    } else {
        todos.iter().position(|t| t.done).unwrap_or(todos.len())
    };
    todos.insert(at, todo);
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_todos_move_to_the_end() {
        let t = |id: i32, done: bool| Todo {
            id,
            text: String::new(),
            done,
        };
        let mut todos = vec![t(1, false), t(2, false), t(3, false), t(4, true)];
        assert_eq!(toggle_and_move(&mut todos, 0), 3);
        assert_eq!(todos.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3, 4, 1]);
        // Reopened: back to the end of the open ones.
        assert_eq!(toggle_and_move(&mut todos, 2), 2);
        assert_eq!(todos.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3, 4, 1]);
        assert!(!todos[2].done);
        assert_eq!(toggle_and_move(&mut todos, 3), 3);
        assert_eq!(todos.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3, 4, 1]);
        assert!(!todos[3].done);
    }
}
