//! Startup-only animation using the same paths as the static brand.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::v_flex;
use gpui_kit::*;

use super::{
    Appearance, CHROME, GRAPHITE, MARK_SVG, Theme, draw_with_shine, mark, wordmark, wordmark_size,
};

const STEP: Duration = Duration::from_millis(50);
const FRAMES: usize = 48;

#[derive(Default)]
struct Frame {
    mark: Option<Arc<Image>>,
    chrome: Option<Arc<Image>>,
    graphite: Option<Arc<Image>>,
}

pub(crate) struct Splash {
    frames: [Frame; FRAMES],
    index: usize,
    animation: Option<Task<()>>,
    painted_mark: Option<Arc<RenderImage>>,
    painted_wordmark: Option<(Appearance, Arc<RenderImage>)>,
}

impl Splash {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            for frame in &mut this.frames {
                for image in [
                    frame.mark.take(),
                    frame.chrome.take(),
                    frame.graphite.take(),
                ]
                .into_iter()
                .flatten()
                {
                    image.release_asset(cx);
                }
            }
        })
        .detach();
        Self {
            frames: std::array::from_fn(|_| Frame::default()),
            index: 0,
            animation: None,
            painted_mark: None,
            painted_wordmark: None,
        }
    }
}

impl Render for Splash {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (mark, wordmark) = if cx.reduce_motion() {
            self.animation = None;
            self.index = 0;
            self.painted_mark = None;
            self.painted_wordmark = None;
            (mark(), wordmark(cx))
        } else {
            self.animation.get_or_insert_with(|| {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(STEP).await;
                        if this
                            .update(cx, |splash, cx| {
                                splash.index = (splash.index + 1) % FRAMES;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            });
            let phase = self.index as f32 / (FRAMES - 1) as f32;
            let frame = &mut self.frames[self.index];
            let network = frame
                .mark
                .get_or_insert_with(|| retain(draw_signal(-20. + 140. * phase), cx));
            let appearance = Theme::installed(cx).appearance;
            let (slot, tone) = match appearance {
                Appearance::Light => (&mut frame.graphite, &GRAPHITE),
                Appearance::Dark => (&mut frame.chrome, &CHROME),
            };
            let word = slot.get_or_insert_with(|| {
                retain(draw_with_shine(tone, Some(-150. + 1275. * phase)), cx)
            });
            if let Some(image) = Arc::clone(network).use_render_image(window, cx) {
                self.painted_mark = Some(image);
            }
            if let Some(image) = Arc::clone(word).use_render_image(window, cx) {
                self.painted_wordmark = Some((appearance, image));
            }
            let mark = self.painted_mark.clone().map_or_else(mark, img);
            let wordmark = self
                .painted_wordmark
                .as_ref()
                .filter(|(painted, _)| *painted == appearance)
                .map_or_else(
                    || wordmark(cx),
                    |(_, image)| wordmark_size(img(Arc::clone(image))),
                );
            (mark, wordmark)
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .gap_5()
            .px_6()
            .child(mark.size(px(168.)))
            .child(wordmark)
    }
}

fn retain(image: Arc<Image>, cx: &mut App) -> Arc<Image> {
    image.claim_asset(cx);
    image
}

fn draw_signal(x: f32) -> Arc<Image> {
    let left = x - 20.;
    let right = x + 20.;
    let gradient = format!(
        r##"<linearGradient id="ortres-signal" x1="{left}" y1="0" x2="{right}" y2="0" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#8e8f99" stop-opacity=".33"/><stop offset=".30" stop-color="#9f7bff"/><stop offset=".5" stop-color="#f2e4ff"/><stop offset=".70" stop-color="#b998ff"/><stop offset="1" stop-color="#8e8f99" stop-opacity=".33"/></linearGradient>"##
    );
    let svg = MARK_SVG.replace(
        r##"<linearGradient id="ortres-signal" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#9f7bff"/><stop offset="1" stop-color="#c4adff"/></linearGradient>"##,
        &gradient,
    ).replace(r##"fill="#b998ff""##, r#"fill="url(#ortres-signal)""#);
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
}
