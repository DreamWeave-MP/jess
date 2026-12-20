use std::time::{Duration, Instant};

use jess::host::pacing::{Clock, Effective, Pace, Presentation, Scheduler, Wait, resolve, wait};

const MS: Duration = Duration::from_millis(1);

fn deadline(wait: Wait) -> Instant {
    match wait {
        Wait::Until(at) => at,
        other => panic!("a timer's wait, not {other:?}"),
    }
}

/// A capped pace keeps to its schedule: a frame that finishes early waits for its slot, and
/// the slots stay a fixed interval apart however long each frame worked.
#[test]
fn a_capped_pace_keeps_to_its_schedule() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let timer = Effective::Timer(MS * 10);
    let mut now = origin;
    for frame in 1..=5u32 {
        let next = deadline(scheduler.wait(now + MS * 3, timer, &Presentation::default()));
        assert_eq!(next, origin + MS * 10 * frame);
        now = next;
        assert_eq!(scheduler.begin(now), MS * 10);
    }
}

/// A frame that runs past its slot is followed at once, and the schedule resumes from it:
/// no burst of frames makes up the slots it missed.
#[test]
fn a_late_frame_does_not_start_a_burst() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let timer = Effective::Timer(MS * 10);
    // The first frame's work takes 35 ms: three slots missed.
    let late = origin + MS * 35;
    assert_eq!(deadline(scheduler.wait(late, timer, &Presentation::default())), late);
    assert_eq!(scheduler.begin(late), MS * 35);
    let next = deadline(scheduler.wait(late + MS, timer, &Presentation::default()));
    assert_eq!(next, late + MS * 10);
}

/// A change of pace applies at the frame's end and rebases on when the last frame began; every
/// delta is the time since the last began, so the deltas add up to the time that passed and
/// the fixed step's accumulation loses nothing to the change.
#[test]
fn a_change_of_pace_rebases_and_loses_no_time() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let mut now = origin;
    let mut total = Duration::ZERO;
    let presentation = Presentation::default();
    let paces = [
        Effective::Timer(MS * 10),
        Effective::Timer(MS * 10),
        Effective::Unpaced,
        Effective::Timer(MS * 4),
        Effective::Timer(MS * 25),
        Effective::Unpaced,
        Effective::Timer(MS * 10),
    ];
    for pace in paces {
        let worked = now + MS * 2;
        let began = scheduler.last();
        let wait = scheduler.wait(worked, pace, &presentation);
        now = match (pace, wait) {
            (Effective::Unpaced, Wait::Now) => worked,
            (Effective::Timer(interval), Wait::Until(at)) => {
                // A timer's first slot after a change is an interval after the last began.
                assert!(at <= began + interval && at >= worked.min(began + interval), "{pace:?}");
                at.max(worked)
            }
            other => panic!("{other:?}"),
        };
        total += scheduler.begin(now);
    }
    assert_eq!(total, now - origin);
}

/// Display pacing waits for the pacing window to present a frame it was given, between half a
/// refresh and two; a frame that gave it nothing waits a refresh.
#[test]
fn display_pacing_waits_on_the_pacing_window_alone() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let refresh = MS * 16;
    let given = Presentation {
        refresh: Some(refresh),
        refresh_confirmed: true,
        waits: true,
        pending: true,
    };
    assert_eq!(
        scheduler.wait(origin + MS, Effective::Display(refresh), &given),
        Wait::Presented {
            not_before: origin + MS * 8,
            give_up: origin + MS * 32,
        }
    );
    let idle = Presentation { pending: false, ..given };
    assert_eq!(
        scheduler.wait(origin + MS, Effective::Display(refresh), &idle),
        Wait::Until(origin + refresh)
    );
}

/// Display pacing with nothing to pace by is a timer at the display's refresh, or the
/// fallback; a cap and no pace resolve to themselves, and the effective pace says which.
#[test]
fn display_pacing_without_a_waiting_window_is_a_timer() {
    let fallback = MS * 20;
    let unknown = Presentation::default();
    assert_eq!(resolve(Pace::Display, &unknown, fallback), Effective::Timer(fallback));
    assert_eq!(resolve(Pace::Display, &unknown, fallback).pace(), Pace::Capped(50));
    let immediate = Presentation {
        refresh: Some(Duration::from_secs(1) / 144),
        refresh_confirmed: true,
        waits: false,
        pending: true,
    };
    assert_eq!(resolve(Pace::Display, &immediate, fallback).pace(), Pace::Capped(144));
    let vsync = Presentation {
        waits: true,
        ..immediate
    };
    assert_eq!(resolve(Pace::Display, &vsync, fallback).pace(), Pace::Display);
    assert_eq!(resolve(Pace::Capped(30), &vsync, fallback).pace(), Pace::Capped(30));
    assert_eq!(resolve(Pace::Unpaced, &vsync, fallback), Effective::Unpaced);
}

/// A clock that moves only when slept on, and oversleeps by `late` every time, as a busy
/// machine's sleeps do.
struct Late {
    now: Instant,
    late: Duration,
}

impl Clock for Late {
    fn now(&mut self) -> Instant {
        self.now
    }

    fn sleep_until(&mut self, at: Instant) {
        if at > self.now {
            self.now = at + self.late;
        }
    }
}

/// Sleeps that overshoot don't drift a cap: each deadline is the last one plus the interval,
/// not the late wake plus the interval, so a hundred frames take a hundred intervals and one
/// overshoot, and no frame begins before its slot.
#[test]
fn oversleeping_does_not_drift_a_cap() {
    let origin = Instant::now();
    let mut clock = Late {
        now: origin,
        late: MS * 3,
    };
    let mut scheduler = Scheduler::new(origin);
    let timer = Effective::Timer(MS * 10);
    for frame in 1..=100u32 {
        let worked = clock.now + MS;
        clock.now = worked;
        let until = scheduler.wait(worked, timer, &Presentation::default());
        wait(until, &mut clock, |_| unreachable!("a timer waits on no window"));
        assert!(clock.now >= origin + MS * 10 * frame, "frame {frame} began before its slot");
        scheduler.begin(clock.now);
    }
    assert_eq!(clock.now, origin + MS * 1000 + MS * 3, "a hundred slots and one overshoot");
}

/// An interval shorter than a frame's work is behind every frame: each begins as soon as the
/// last ends, with no wait and no burst, and the deltas are the work.
#[test]
fn an_interval_shorter_than_the_work_runs_back_to_back() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let timer = Effective::Timer(MS);
    let mut now = origin;
    for _ in 0..50 {
        now += MS * 4;
        assert_eq!(scheduler.wait(now, timer, &Presentation::default()), Wait::Until(now));
        assert_eq!(scheduler.begin(now), MS * 4);
    }
}

/// Display pacing waits for the window until it gives up, and then at least until half a
/// refresh has passed: a present that came at once, from a driver whose presenting doesn't
/// wait, still waits out the half refresh, and one that never comes waits only to the give-up.
#[test]
fn a_display_wait_is_floored_at_half_a_refresh_and_capped_at_two() {
    let origin = Instant::now();
    let refresh = MS * 16;
    let pending = Presentation {
        refresh: Some(refresh),
        refresh_confirmed: true,
        waits: true,
        pending: true,
    };
    let mut scheduler = Scheduler::new(origin);
    let at_once = scheduler.wait(origin + MS, Effective::Display(refresh), &pending);
    let mut clock = Late {
        now: origin + MS,
        late: Duration::ZERO,
    };
    let mut asked = None;
    let waited = wait(at_once, &mut clock, |give_up| {
        asked = Some(give_up);
        true
    });
    assert_eq!(asked, Some(origin + MS * 32), "it waits on the window at most two refreshes");
    assert_eq!(clock.now, origin + MS * 8, "and at least half of one");
    assert_eq!(waited, MS * 7);
}

/// Paces can change in any order, frame after frame, and every frame's wait is decided by the
/// pace in effect at its end: display to timer to display again, through no pace at all.
#[test]
fn transitions_between_every_pace_are_decided_at_the_frame_s_end() {
    let origin = Instant::now();
    let mut scheduler = Scheduler::new(origin);
    let refresh = MS * 8;
    let display = Presentation {
        refresh: Some(refresh),
        refresh_confirmed: true,
        waits: true,
        pending: true,
    };
    let mut now = origin;
    for (effective, expected) in [
        (Effective::Display(refresh), "presented"),
        (Effective::Timer(MS * 10), "until"),
        (Effective::Display(refresh), "presented"),
        (Effective::Unpaced, "now"),
        (Effective::Timer(MS * 10), "until"),
        (Effective::Timer(MS * 10), "until"),
        (Effective::Display(refresh), "presented"),
    ] {
        let began = scheduler.last();
        let decided = scheduler.wait(now + MS, effective, &display);
        // The driver honours each wait: the next frame begins when it says, or after the work.
        let (kind, next) = match decided {
            Wait::Presented { not_before, .. } => {
                assert_eq!(not_before, began + refresh / 2);
                ("presented", not_before.max(now + MS))
            }
            Wait::Until(at) => {
                assert!(at <= began + MS * 10, "a timer is never later than its interval");
                ("until", at.max(now + MS))
            }
            Wait::Now => ("now", now + MS),
        };
        assert_eq!(kind, expected, "{effective:?}");
        now = next;
        scheduler.begin(now);
    }
}

#[test]
fn paces_parse_and_print_as_the_command_line_takes_them() {
    for (text, pace) in [
        ("display", Some(Pace::Display)),
        ("unpaced", Some(Pace::Unpaced)),
        ("1", Some(Pace::Capped(1))),
        ("1000", Some(Pace::Capped(1000))),
        ("0", None),
        ("1001", None),
        ("60.5", None),
        ("fast", None),
        ("", None),
    ] {
        assert_eq!(Pace::parse(text), pace, "{text:?}");
        if let Some(pace) = pace {
            assert_eq!(pace.to_string(), text);
        }
    }
}
