//! The context notice: how full the window is, told once when the context passes a threshold and once after a compaction.

use super::CompactPolicy;
use super::CompactSettings;
use super::ContextReading;
use super::antigravity_fresh_replay_limit;
use super::positive;
use crate::run::Run;

#[derive(Default)]
pub(crate) struct ContextNotice {
    delivered: u64,
    pending: u64,
    compacted: Option<u64>,
}

impl ContextNotice {
    pub(super) fn after_compaction(tokens: u64) -> Self {
        Self { compacted: Some(tokens), ..Self::default() }
    }

    fn render(&mut self, reading: ContextReading, settings: &CompactSettings) -> Option<String> {
        let policy = CompactPolicy::resolve(settings);
        let window = positive(policy.as_ref().map(|p| p.boundary_tokens).or(settings.context_window))?;
        let (used, source) = match self.compacted {
            Some(n) => (n, "after compaction (estimated)"),
            None if !reading.stale_after_compact => (reading.tokens?, "last measured"),
            None => return None,
        };
        let pct = used.saturating_mul(100) / window;
        self.pending = match pct {
            85.. => 85,
            70.. => 70,
            _ => 0,
        };
        if self.compacted.is_none() && self.pending <= self.delivered {
            return None;
        }
        let auto = policy.map_or_else(|| "off".to_owned(), |p| format!("trigger {} tokens", p.trigger_tokens));
        Some(format!("[mixdog-runtime] Context {source}: {used}/{window} tokens ({pct}%). Automatic compaction: {auto}."))
    }

    pub(crate) fn delivered(&mut self) {
        self.delivered = self.delivered.max(self.pending);
        self.compacted = None;
    }
}

impl Run {
    /// The tail reminder of the request about to leave: its route's, then the context notice on a line after it. The
    /// Antigravity CLI gets no notice: a compaction fits its replay to a byte limit the notice would go over.
    pub(crate) fn request_reminder(&mut self) -> Option<String> {
        let notice = self.config.compact.as_ref().and_then(|settings| self.context_notice.render(self.context, settings)).filter(|_| {
            !self.config.hidden_agent && !self.compaction_guard.is_stopped() && antigravity_fresh_replay_limit(self.provider.id().as_str()).is_none()
        });
        match (self.pending_tail_reminder(), notice) {
            (Some(route), Some(notice)) => Some(format!("{route}\n{notice}")),
            (route, notice) => route.or(notice),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_notices_are_sparse_and_recover_after_compaction() {
        let settings = CompactSettings { auto: true, context_window: Some(1_000), token_calibration: 1.0, ..CompactSettings::default() };
        let mut meter = ContextNotice::default();
        let read = |n| ContextReading { tokens: Some(n), stale_after_compact: false };
        assert!(meter.render(read(850), &CompactSettings::default()).is_none());
        assert!(meter.render(read(699), &settings).is_none());
        let first = meter.render(read(700), &settings).unwrap();
        assert!(first.contains("70%"));
        assert_eq!(meter.render(read(700), &settings).unwrap(), first);
        meter.delivered();
        assert!(meter.render(read(849), &settings).is_none());
        assert!(meter.render(read(850), &settings).unwrap().contains("85%"));
        meter.delivered();
        assert!(meter.render(read(990), &settings).is_none());
        meter = ContextNotice::after_compaction(315);
        let stale = ContextReading { tokens: Some(910), stale_after_compact: true };
        assert!(meter.render(stale, &settings).unwrap().contains("estimated): 315/1000"));
        meter.delivered();
        assert!(meter.render(stale, &settings).is_none());
        assert!(meter.render(read(701), &settings).is_some());
    }
}
