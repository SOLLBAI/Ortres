#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PhoneNavigation {
    Orbit { x: f64, y: f64 },
    Zoom { delta: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WheelInput {
    pub delta_x: f64,
    pub delta_y: f64,
    pub delta_mode: f64,
    pub ctrl_key: bool,
    pub width: f64,
    pub height: f64,
}

pub fn phone_wheel_navigation(input: WheelInput) -> Option<PhoneNavigation> {
    if !input.delta_x.is_finite()
        || !input.delta_y.is_finite()
        || !input.width.is_finite()
        || !input.height.is_finite()
        || input.width <= 0.0
        || input.height <= 0.0
    {
        return None;
    }
    if input.delta_mode != 0.0 && input.delta_mode != 1.0 && input.delta_mode != 2.0 {
        return None;
    }
    let unit = if input.delta_mode == 1.0 {
        16.0
    } else if input.delta_mode == 2.0 {
        input.height
    } else {
        1.0
    };
    let clamp = |value: f64, limit: f64| limit.min((-limit).max(value));
    if input.ctrl_key {
        Some(PhoneNavigation::Zoom {
            delta: clamp(-input.delta_y * unit * 0.01, 1.0),
        })
    } else {
        Some(PhoneNavigation::Orbit {
            x: clamp((-input.delta_x * unit) / input.width, 0.25),
            y: clamp((-input.delta_y * unit) / input.height, 0.25),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionMode {
    Touch,
    Orbit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Begin,
    Move,
    End,
}

pub trait PhoneInteractionHost {
    fn screen_point(&mut self, point: Point, captured: bool) -> Option<Point>;
    fn touch(&mut self, phase: TouchPhase, point: Point);
    fn orbit(&mut self, delta_x: f64, delta_y: f64);
    fn zoom_by(&mut self, log_delta: f64);
    fn on_interaction_active(&mut self, _active: bool, _mode: InteractionMode) {}
}

#[derive(Debug, Clone)]
struct Active {
    id: i64,
    mode: InteractionMode,
    last: Point,
    screen: Option<Point>,
}

#[derive(Debug, Clone, Default)]
pub struct PhoneInteraction {
    active: Option<Active>,
}

impl PhoneInteraction {
    pub fn new() -> Self {
        Self { active: None }
    }

    pub fn navigate(
        &mut self,
        host: &mut impl PhoneInteractionHost,
        gesture: PhoneNavigation,
    ) -> bool {
        if self.active.is_some() {
            return false;
        }
        match gesture {
            PhoneNavigation::Zoom { delta } => host.zoom_by(delta),
            PhoneNavigation::Orbit { x, y } => host.orbit(x, y),
        }
        true
    }

    pub fn end_wheel(&mut self, host: &mut impl PhoneInteractionHost) {
        if self.active.is_none() {
            host.on_interaction_active(false, InteractionMode::Orbit);
        }
    }

    pub fn begin(
        &mut self,
        host: &mut impl PhoneInteractionHost,
        id: i64,
        point: Point,
        force_orbit: bool,
    ) -> bool {
        if self.active.is_some() {
            return false;
        }
        let screen = if force_orbit {
            None
        } else {
            host.screen_point(point, false)
        };
        let mode = if screen.is_some() {
            InteractionMode::Touch
        } else {
            InteractionMode::Orbit
        };
        self.active = Some(Active {
            id,
            mode,
            last: point,
            screen,
        });
        host.on_interaction_active(true, mode);
        if let Some(s) = screen {
            host.touch(TouchPhase::Begin, s);
        }
        true
    }

    pub fn move_to(&mut self, host: &mut impl PhoneInteractionHost, id: i64, point: Point) {
        let active = match &mut self.active {
            Some(a) if a.id == id => a,
            _ => return,
        };
        if active.mode == InteractionMode::Touch {
            if let Some(screen) = host.screen_point(point, true) {
                active.screen = Some(screen);
                host.touch(TouchPhase::Move, screen);
            }
        } else {
            host.orbit(point.x - active.last.x, point.y - active.last.y);
        }
        active.last = point;
    }

    pub fn end(&mut self, host: &mut impl PhoneInteractionHost, id: Option<i64>) {
        let active = match &self.active {
            Some(a) if id.is_none_or(|req_id| a.id == req_id) => a.clone(),
            _ => return,
        };
        self.active = None;
        if active.mode == InteractionMode::Touch
            && let Some(screen) = active.screen
        {
            host.touch(TouchPhase::End, screen);
        }
        host.on_interaction_active(false, active.mode);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn base_input() -> WheelInput {
        WheelInput {
            width: 400.0,
            height: 800.0,
            delta_x: 16.0,
            delta_y: 32.0,
            delta_mode: 0.0,
            ctrl_key: false,
        }
    }

    #[test]
    fn wheel_orbit() {
        let nav = phone_wheel_navigation(base_input()).unwrap();
        match nav {
            PhoneNavigation::Orbit { x, y } => {
                assert!((x - (-0.04)).abs() < 1e-12);
                assert!((y - (-0.04)).abs() < 1e-12);
            }
            _ => panic!("expected orbit"),
        }

        let mut input = base_input();
        input.delta_x = 1.0;
        input.delta_y = 2.0;
        input.delta_mode = 1.0;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Orbit { x, y } => {
                assert!((x - (-0.04)).abs() < 1e-12);
                assert!((y - (-0.04)).abs() < 1e-12);
            }
            _ => panic!("expected orbit"),
        }

        let mut input = base_input();
        input.delta_x = 1.0;
        input.delta_y = 1.0;
        input.delta_mode = 2.0;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Orbit { x, y } => {
                assert!((x - (-0.25)).abs() < 1e-12);
                assert!((y - (-0.25)).abs() < 1e-12);
            }
            _ => panic!("expected orbit"),
        }

        let mut input = base_input();
        input.delta_x = -200.0;
        input.delta_y = -100.0;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Orbit { x, y } => {
                assert!((x - 0.25).abs() < 1e-12);
                assert!((y - 0.125).abs() < 1e-12);
            }
            _ => panic!("expected orbit"),
        }

        let mut input = base_input();
        input.delta_x = 0.0;
        input.delta_y = 0.0;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Orbit { x, y } => {
                assert_eq!(x, 0.0);
                assert_eq!(y, 0.0);
                assert!(x.is_sign_negative());
                assert!(y.is_sign_negative());
            }
            _ => panic!("expected orbit"),
        }
    }

    #[test]
    fn wheel_zoom() {
        let mut input = base_input();
        input.ctrl_key = true;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Zoom { delta } => {
                assert!((delta - (-0.32)).abs() < 1e-12);
            }
            _ => panic!("expected zoom"),
        }

        let mut input = base_input();
        input.delta_y = -10000.0;
        input.ctrl_key = true;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Zoom { delta } => {
                assert_eq!(delta, 1.0);
            }
            _ => panic!("expected zoom"),
        }

        let mut input = base_input();
        input.delta_y = 50.0;
        input.delta_mode = 1.0;
        input.ctrl_key = true;
        let nav = phone_wheel_navigation(input).unwrap();
        match nav {
            PhoneNavigation::Zoom { delta } => {
                assert_eq!(delta, -1.0);
            }
            _ => panic!("expected zoom"),
        }
    }

    #[test]
    fn wheel_none() {
        let mut input = base_input();
        input.width = 0.0;
        assert!(phone_wheel_navigation(input).is_none());

        let mut input = base_input();
        input.delta_y = f64::NAN;
        assert!(phone_wheel_navigation(input).is_none());

        let mut input = base_input();
        input.delta_mode = 9.0;
        assert!(phone_wheel_navigation(input).is_none());

        let mut input = base_input();
        input.delta_mode = 0.5;
        assert!(phone_wheel_navigation(input).is_none());

        let mut input = base_input();
        input.height = -1.0;
        assert!(phone_wheel_navigation(input).is_none());

        let mut input = base_input();
        input.delta_x = f64::INFINITY;
        assert!(phone_wheel_navigation(input).is_none());
    }

    struct Recorder {
        calls: Vec<String>,
        screen_results: Vec<Option<Point>>,
        screen_idx: usize,
        screen_captured: Vec<bool>,
    }

    impl Recorder {
        fn new(results: Vec<Option<Point>>) -> Self {
            Self {
                calls: Vec::new(),
                screen_results: results,
                screen_idx: 0,
                screen_captured: Vec::new(),
            }
        }
    }

    impl PhoneInteractionHost for Recorder {
        fn screen_point(&mut self, point: Point, captured: bool) -> Option<Point> {
            self.screen_captured.push(captured);
            let res = if self.screen_idx < self.screen_results.len() {
                self.screen_results[self.screen_idx]
            } else {
                self.screen_results.last().copied().flatten()
            };
            self.screen_idx += 1;
            self.calls.push(format!(
                "screen_point({},{},{})",
                point.x, point.y, captured
            ));
            res
        }
        fn touch(&mut self, phase: TouchPhase, point: Point) {
            self.calls
                .push(format!("touch({:?},{},{})", phase, point.x, point.y));
        }
        fn orbit(&mut self, dx: f64, dy: f64) {
            self.calls.push(format!("orbit({},{})", dx, dy));
        }
        fn zoom_by(&mut self, d: f64) {
            self.calls.push(format!("zoom_by({})", d));
        }
        fn on_interaction_active(&mut self, active: bool, mode: InteractionMode) {
            self.calls.push(format!("on_active({},{:?})", active, mode));
        }
    }

    #[test]
    fn interaction_touch_flow() {
        let mut host = Recorder::new(vec![
            Some(Point { x: 0.2, y: 0.3 }),
            Some(Point { x: 1.0, y: 0.6 }),
        ]);
        let mut inter = PhoneInteraction::new();
        assert!(inter.begin(&mut host, 1, Point { x: 0.4, y: 0.3 }, false));
        assert!(!inter.begin(&mut host, 2, Point { x: 0.2, y: 0.2 }, false));
        inter.move_to(&mut host, 2, Point { x: 0.8, y: 0.8 });
        inter.move_to(&mut host, 1, Point { x: 1.3, y: 0.6 });
        inter.end(&mut host, Some(2));
        inter.end(&mut host, None);
        inter.end(&mut host, Some(1));

        let touch_calls: Vec<&String> = host
            .calls
            .iter()
            .filter(|c| c.starts_with("touch"))
            .collect();
        assert_eq!(
            touch_calls,
            vec![
                "touch(Begin,0.2,0.3)",
                "touch(Move,1,0.6)",
                "touch(End,1,0.6)"
            ]
        );
        assert!(host.calls.iter().all(|c| !c.starts_with("orbit")));
        assert_eq!(host.screen_captured, vec![false, true]);
    }

    #[test]
    fn interaction_navigate_blocked_and_allowed() {
        let mut host = Recorder::new(vec![Some(Point { x: 0.5, y: 0.5 })]);
        let mut inter = PhoneInteraction::new();
        assert!(inter.begin(&mut host, 1, Point { x: 0.5, y: 0.5 }, false));
        assert!(!inter.navigate(&mut host, PhoneNavigation::Zoom { delta: 0.2 }));
        assert!(!inter.navigate(&mut host, PhoneNavigation::Orbit { x: 0.1, y: 0.2 }));
        inter.end(&mut host, None);

        let mut host2 = Recorder::new(vec![Some(Point { x: 0.5, y: 0.5 })]);
        let mut inter2 = PhoneInteraction::new();
        assert!(inter2.begin(&mut host2, 2, Point { x: 0.5, y: 0.5 }, true));
        assert!(!inter2.navigate(&mut host2, PhoneNavigation::Zoom { delta: 0.2 }));
        inter2.end(&mut host2, None);

        let mut host3 = Recorder::new(vec![]);
        let mut inter3 = PhoneInteraction::new();
        assert!(inter3.navigate(&mut host3, PhoneNavigation::Zoom { delta: 0.2 }));
        assert!(inter3.navigate(&mut host3, PhoneNavigation::Orbit { x: 0.1, y: 0.2 }));
        assert_eq!(host3.calls, vec!["zoom_by(0.2)", "orbit(0.1,0.2)"]);
    }

    #[test]
    fn interaction_end_wheel() {
        let mut host = Recorder::new(vec![Some(Point { x: 0.5, y: 0.5 })]);
        let mut inter = PhoneInteraction::new();
        inter.end_wheel(&mut host);
        assert_eq!(host.calls, vec!["on_active(false,Orbit)"]);

        let mut host2 = Recorder::new(vec![Some(Point { x: 0.5, y: 0.5 })]);
        let mut inter2 = PhoneInteraction::new();
        assert!(inter2.begin(&mut host2, 1, Point { x: 0.5, y: 0.5 }, false));
        host2.calls.clear();
        inter2.end_wheel(&mut host2);
        assert!(host2.calls.is_empty());

        let mut host3 = Recorder::new(vec![Some(Point { x: 0.5, y: 0.5 })]);
        let mut inter3 = PhoneInteraction::new();
        assert!(inter3.begin(&mut host3, 1, Point { x: 0.5, y: 0.5 }, false));
        host3.calls.clear();
        inter3.end(&mut host3, Some(1));
        assert_eq!(
            host3.calls,
            vec!["touch(End,0.5,0.5)", "on_active(false,Touch)"]
        );
    }
}
