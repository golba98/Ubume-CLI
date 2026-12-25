//! The one-shot startup logo animation, owned above transcript clear and resize remounts. A
//! port of the reference's `useStartupLogoAnimation` hook
//! (`src/ui/render/useStartupLogoAnimation.ts`) as a state machine driven by the caller's
//! clock.
//!
//! The caller creates it when the header mounts, passes every change of the `enabled` input
//! to [`StartupLogoAnimation::set_enabled`], and when the time reported by
//! [`StartupLogoAnimation::next_deadline`] has come calls [`StartupLogoAnimation::fire`] with
//! the clock's reading at that moment. Times are monotonic milliseconds (the reference reads
//! `performance.now()`); frames are 40 ms apart.

use super::startup_animation::{
    STARTUP_LOGO_FRAMES, StartupLogoAnimationFrame, final_startup_logo_frame,
};
use ubume_core::Millis;

/// A pending frame timer: set at `scheduled_at` to fire `delay` milliseconds later.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimationTimer {
    /// The clock reading when the timer was set.
    pub scheduled_at: Millis,
    /// How long after that it fires.
    pub delay: Millis,
}

/// The animation's state.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupLogoAnimation {
    enabled: bool,
    /// The frame last rendered.
    index: usize,
    /// The frame the timer chain has reached.
    position: usize,
    started_at: Millis,
    timer: Option<AnimationTimer>,
    mounted: bool,
}

fn last_index() -> usize {
    STARTUP_LOGO_FRAMES.len() - 1
}

impl StartupLogoAnimation {
    /// Mounts the animation at clock reading `now`. Disabled, it starts complete.
    pub fn new(enabled: bool, now: Millis) -> StartupLogoAnimation {
        let index = if enabled { 0 } else { last_index() };
        let mut animation = StartupLogoAnimation {
            enabled,
            index,
            position: index,
            started_at: 0.0,
            timer: None,
            mounted: true,
        };
        animation.run_effect(now);
        animation
    }

    /// The effect that runs on mount and whenever `enabled` changes.
    fn run_effect(&mut self, now: Millis) {
        if !self.enabled {
            self.position = last_index();
            self.index = self.position;
            return;
        }
        self.started_at = now - STARTUP_LOGO_FRAMES[self.position].at_ms;
        self.schedule_next(now);
    }

    fn schedule_next(&mut self, now: Millis) {
        let Some(next) = STARTUP_LOGO_FRAMES.get(self.position + 1) else {
            return;
        };
        let delay = (next.at_ms - (now - self.started_at)).max(0.0);
        self.timer = Some(AnimationTimer {
            scheduled_at: now,
            delay,
        });
    }

    /// Passes the current `enabled` input. Turning it off settles a running animation on its
    /// final frame and cancels the timer; turning it back on never restarts it.
    pub fn set_enabled(&mut self, enabled: bool, now: Millis) {
        if !self.mounted || enabled == self.enabled {
            return;
        }
        self.timer = None;
        self.enabled = enabled;
        self.run_effect(now);
    }

    /// The pending timer, if any.
    pub fn timer(&self) -> Option<AnimationTimer> {
        self.timer
    }

    /// When the pending timer fires, if one is set.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.timer.map(|timer| timer.scheduled_at + timer.delay)
    }

    /// Runs the pending timer; `now` is the clock reading when it runs. A late call skips
    /// overdue frames instead of extending the entrance. Returns whether the frame changed.
    pub fn fire(&mut self, now: Millis) -> bool {
        if self.timer.take().is_none() {
            return false;
        }
        let before = self.index;
        let elapsed = now - self.started_at;
        loop {
            self.position += 1;
            let more = self.position + 1 < STARTUP_LOGO_FRAMES.len()
                && STARTUP_LOGO_FRAMES[self.position + 1].at_ms <= elapsed;
            if !more {
                break;
            }
        }
        self.index = self.position;
        self.schedule_next(now);
        self.index != before
    }

    /// Unmounts: cancels pending work; nothing changes afterwards.
    pub fn unmount(&mut self) {
        self.timer = None;
        self.mounted = false;
    }

    /// The frame to draw.
    pub fn frame(&self) -> &'static StartupLogoAnimationFrame {
        if self.enabled {
            &STARTUP_LOGO_FRAMES[self.index]
        } else {
            final_startup_logo_frame()
        }
    }
}
