//! The icons of tool rows, drawn from lines so that they need no icon font
//! (`TimelineToolActivityIcon.tsx` in the web app).

use eframe::egui::{Color32, Pos2, Rect, Shape, Stroke, Ui, Vec2, pos2, vec2};

/// `WorkEntryIconName`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icon {
    Bot,
    Brain,
    Browser,
    TodoList,
    Alert,
    Computer,
    Code,
    Device,
    Eye,
    Globe,
    Hammer,
    Message,
    Search,
    Edit,
    Terminal,
    PullRequest,
    Ortres,
    Wrench,
    #[default]
    Zap,
}

/// Draws on a grid of 24 by 24, as the web app's icons are.
struct Pen<'a> {
    ui: &'a Ui,
    at: Rect,
    stroke: Stroke,
}

impl Pen<'_> {
    fn point(&self, x: f32, y: f32) -> Pos2 {
        let scale = self.at.width() / 24.0;
        self.at.min + vec2(x * scale, y * scale)
    }

    fn line(&self, points: &[(f32, f32)]) {
        let points = points.iter().map(|(x, y)| self.point(*x, *y)).collect();
        self.ui.painter().add(Shape::line(points, self.stroke));
    }

    fn circle(&self, x: f32, y: f32, radius: f32) {
        let radius = radius * self.at.width() / 24.0;
        let center = self.point(x, y);
        self.ui.painter().circle_stroke(center, radius, self.stroke);
    }

    fn dot(&self, x: f32, y: f32) {
        let center = self.point(x, y);
        let fill = self.stroke.color;
        self.ui.painter().circle_filled(center, 1.0, fill);
    }

    fn frame(&self, x: f32, y: f32, width: f32, height: f32) {
        let rect = Rect::from_min_max(self.point(x, y), self.point(x + width, y + height));
        let middle = eframe::egui::StrokeKind::Middle;
        self.ui
            .painter()
            .rect_stroke(rect, 1.5, self.stroke, middle);
    }
}

pub fn draw(ui: &Ui, center: Pos2, size: f32, icon: Icon, tint: Color32) {
    let pen = Pen {
        ui,
        at: Rect::from_center_size(center, Vec2::splat(size)),
        stroke: Stroke::new(1.3, tint),
    };
    match icon {
        Icon::Bot => {
            pen.frame(4.0, 8.0, 16.0, 12.0);
            pen.line(&[(12.0, 8.0), (12.0, 4.0), (8.0, 4.0)]);
            pen.dot(9.0, 14.0);
            pen.dot(15.0, 14.0);
        }
        Icon::Brain => {
            pen.circle(8.5, 9.0, 4.5);
            pen.circle(15.5, 9.0, 4.5);
            pen.circle(8.5, 15.5, 4.5);
            pen.circle(15.5, 15.5, 4.5);
        }
        Icon::Browser => {
            pen.frame(3.0, 4.0, 18.0, 16.0);
            pen.line(&[(3.0, 9.0), (21.0, 9.0)]);
            pen.dot(6.5, 6.5);
        }
        Icon::TodoList => {
            pen.frame(3.0, 5.0, 6.0, 6.0);
            pen.line(&[(3.0, 17.0), (5.0, 19.0), (9.0, 15.0)]);
            for y in [6.0, 12.0, 18.0] {
                pen.line(&[(13.0, y), (21.0, y)]);
            }
        }
        Icon::Alert => {
            pen.circle(12.0, 12.0, 9.5);
            pen.line(&[(12.0, 7.5), (12.0, 13.0)]);
            pen.dot(12.0, 16.5);
        }
        Icon::Computer => {
            pen.frame(2.0, 3.0, 20.0, 14.0);
            pen.line(&[(8.0, 21.0), (16.0, 21.0)]);
            pen.line(&[(12.0, 17.0), (12.0, 21.0)]);
        }
        Icon::Code => {
            pen.line(&[(7.0, 6.0), (2.0, 12.0), (7.0, 18.0)]);
            pen.line(&[(17.0, 6.0), (22.0, 12.0), (17.0, 18.0)]);
            pen.line(&[(14.0, 4.0), (10.0, 20.0)]);
        }
        Icon::Device => {
            pen.frame(6.0, 2.0, 12.0, 20.0);
            pen.dot(12.0, 18.0);
        }
        Icon::Eye => {
            let top = [
                (2.0, 12.0),
                (6.0, 7.5),
                (12.0, 5.5),
                (18.0, 7.5),
                (22.0, 12.0),
            ];
            pen.line(&top);
            pen.line(&top.map(|(x, y)| (x, 24.0 - y)));
            pen.circle(12.0, 12.0, 3.0);
        }
        Icon::Globe => {
            pen.circle(12.0, 12.0, 9.5);
            pen.line(&[(2.5, 12.0), (21.5, 12.0)]);
            for side in [-1.0, 1.0] {
                let edge = [0.0, 3.4, 4.2, 3.4, 0.0].map(|x| 12.0 + side * x);
                let down = [2.5, 7.5, 12.0, 16.5, 21.5];
                let arc: Vec<_> = edge.into_iter().zip(down).collect();
                pen.line(&arc);
            }
        }
        Icon::Hammer => {
            pen.line(&[(14.0, 10.0), (5.0, 20.0)]);
            pen.line(&[
                (9.0, 4.0),
                (15.0, 4.0),
                (21.0, 11.0),
                (18.0, 14.0),
                (9.0, 4.0),
            ]);
        }
        Icon::Message => {
            pen.circle(12.0, 11.5, 9.0);
            pen.line(&[(5.0, 17.5), (3.0, 22.0), (8.5, 20.0)]);
        }
        Icon::Search => {
            pen.circle(11.0, 11.0, 7.5);
            pen.line(&[(16.5, 16.5), (21.5, 21.5)]);
        }
        Icon::Edit => {
            let page = [
                (12.0, 4.0),
                (4.0, 4.0),
                (4.0, 20.0),
                (20.0, 20.0),
                (20.0, 12.0),
            ];
            pen.line(&page);
            pen.line(&[(20.5, 3.5), (10.0, 14.0)]);
        }
        Icon::Terminal => {
            pen.line(&[(4.0, 6.0), (10.0, 12.0), (4.0, 18.0)]);
            pen.line(&[(12.0, 19.0), (20.0, 19.0)]);
        }
        Icon::PullRequest => {
            pen.circle(6.0, 6.0, 3.0);
            pen.circle(18.0, 18.0, 3.0);
            pen.line(&[(6.0, 9.0), (6.0, 21.0)]);
            pen.line(&[(12.0, 6.0), (18.0, 6.0), (18.0, 15.0)]);
        }
        Icon::Ortres => {
            pen.circle(12.0, 12.0, 9.0);
            pen.circle(12.0, 12.0, 3.5);
        }
        Icon::Wrench => {
            pen.line(&[(4.0, 20.0), (13.5, 10.5)]);
            let jaw = [
                (19.0, 3.5),
                (14.0, 4.5),
                (13.0, 10.0),
                (18.5, 11.0),
                (21.0, 6.0),
            ];
            pen.line(&jaw);
        }
        Icon::Zap => {
            let bolt = [
                (13.0, 2.0),
                (4.0, 14.0),
                (12.0, 14.0),
                (11.0, 22.0),
                (20.0, 10.0),
                (12.0, 10.0),
                (13.0, 2.0),
            ];
            pen.line(&bolt);
        }
    }
}

/// A triangle that points right when closed and down when open.
pub fn chevron(ui: &Ui, center: Pos2, open: bool, tint: Color32) {
    let points = if open {
        [pos2(-3.5, -2.0), pos2(3.5, -2.0), pos2(0.0, 3.0)]
    } else {
        [pos2(-2.0, -3.5), pos2(3.0, 0.0), pos2(-2.0, 3.5)]
    };
    let points = points.map(|point| center + point.to_vec2()).to_vec();
    let triangle = Shape::convex_polygon(points, tint, Stroke::NONE);
    ui.painter().add(triangle);
}
