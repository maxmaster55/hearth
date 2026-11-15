//! Hearth's side of the shared jobs panel.

use hearth_proto::{Job, JobState};
pub(crate) use hearth_ui::jobs::wire;

use crate::Ui;

impl Ui {
    /// Jobs already running when this tab connected.
    pub(crate) fn adopt_jobs(&mut self, jobs: Vec<Job>) {
        hearth_ui::jobs::adopt(jobs);
    }

    pub(crate) fn on_job(&mut self, id: u64, title: String, state: JobState, line: Option<String>) {
        if hearth_ui::jobs::on_job(id, title, state, line) {
            // A catalog page or app page may now be out of date.
            self.after_job();
        }
    }
}
