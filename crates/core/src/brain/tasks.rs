//! The planner's own to-do list (`task add|activate|done`) and its notes.
//! Follows Freefall's `TaskStore`, kept in memory for one run.

pub struct TaskList {
    tasks: Vec<Item>,
    /// Each note and the task it belongs to.
    notes: Vec<(Option<u32>, String)>,
}

struct Item {
    id: u32,
    title: String,
    status: &'static str,
}

impl TaskList {
    /// A list with the run's task in it, active.
    pub fn new(task: &str) -> TaskList {
        let mut list = TaskList {
            tasks: Vec::new(),
            notes: Vec::new(),
        };
        list.add(task, true);
        list
    }

    /// The new task's id and status: active when asked or when none is.
    pub fn add(&mut self, title: &str, activate: bool) -> (u32, &'static str) {
        let id = self.tasks.len() as u32 + 1;
        let mut status = "queued";
        if activate || self.active().is_none() {
            self.deactivate();
            status = "active";
        }
        self.tasks.push(Item {
            id,
            title: title.into(),
            status,
        });
        (id, status)
    }

    fn deactivate(&mut self) {
        for t in self.tasks.iter_mut().filter(|t| t.status == "active") {
            t.status = "queued";
        }
    }

    fn get(&mut self, id: i64) -> Option<&mut Item> {
        self.tasks.iter_mut().find(|t| i64::from(t.id) == id)
    }

    pub fn activate(&mut self, id: i64) -> bool {
        if self.get(id).is_none() {
            return false;
        }
        self.deactivate();
        self.get(id).map(|t| t.status = "active").is_some()
    }

    pub fn done(&mut self, id: i64) -> bool {
        self.get(id).map(|t| t.status = "done").is_some()
    }

    pub fn active(&self) -> Option<u32> {
        self.tasks.iter().find(|t| t.status == "active").map(|t| t.id)
    }

    pub fn note_for(&mut self, task: Option<u32>, text: &str) {
        self.notes.push((task, text.into()));
    }

    /// The last ten notes of the active task (none without one).
    pub fn notes(&self) -> Vec<String> {
        let Some(active) = self.active() else {
            return Vec::new();
        };
        let mine: Vec<&String> = self
            .notes
            .iter()
            .filter(|(t, _)| *t == Some(active))
            .map(|(_, n)| n)
            .collect();
        mine[mine.len().saturating_sub(10)..]
            .iter()
            .map(|n| n.to_string())
            .collect()
    }

    /// `#1 [active] Save the file`, one line per task not done; "none".
    pub fn summary(&self) -> String {
        let lines: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.status != "done")
            .map(|t| format!("#{} [{}] {}", t.id, t.status, t.title))
            .collect();
        if lines.is_empty() {
            "none".into()
        } else {
            lines.join("\n")
        }
    }
}
