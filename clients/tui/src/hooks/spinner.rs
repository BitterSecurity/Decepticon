//! Animation frames while work is in progress.

use std::time::Duration;

use tokio::time::Instant;

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub const INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, Default)]
pub struct Spinner(Option<Instant>);

impl Spinner {
    /// Start on activation and reset when inactive.
    pub fn set_active(&mut self, active: bool) {
        self.0 = active.then(|| self.0.unwrap_or_else(Instant::now));
    }

    pub fn is_active(&self) -> bool {
        self.0.is_some()
    }

    pub fn tick(&self) -> usize {
        let elapsed = self
            .0
            .map(|since| since.elapsed().as_millis())
            .unwrap_or_default();
        (elapsed / INTERVAL.as_millis()) as usize
    }

    /// When the next frame is due.
    pub fn deadline(&self) -> Option<Instant> {
        let frames = u32::try_from(self.tick() + 1).unwrap_or(u32::MAX);
        self.0.map(|since| since + INTERVAL.saturating_mul(frames))
    }

    pub fn frame(&self) -> &'static str {
        FRAMES[self.tick() % FRAMES.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn advances_every_interval_and_resets_when_inactive() {
        let mut spinner = Spinner::default();
        spinner.set_active(true);
        tokio::time::sleep(Duration::from_millis(150) * 11).await;
        spinner.set_active(true);
        assert_eq!((spinner.tick(), spinner.frame()), (11, "⠙"));
        spinner.set_active(false);
        assert_eq!((spinner.tick(), spinner.frame()), (0, "⠋"));
    }
}
