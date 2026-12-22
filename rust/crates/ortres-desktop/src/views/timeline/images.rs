//! Pictures in messages. The server signs a short-lived URL for each (`assets.createUrl`); the
//! file is decoded and shrunk off the frame thread, and only its texture is kept.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use eframe::egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TexturePoll};
use eframe::egui::{
    Color32, ColorImage, Context, TextureHandle, TextureOptions, Vec2, generate_loader_id, vec2,
};
use ortres_client::connection::Session;
use ortres_client::markdown_images::{MarkdownImageSource, classify_markdown_image_source};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

/// The image of an attachment id.
pub const ATTACHMENT_SCHEME: &str = "ortres-attachment:";
/// An image a message names by path.
pub const MARKDOWN_SCHEME: &str = "ortres-markdown:";
const UNAVAILABLE: &str = "Image unavailable";

const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
/// The longest side kept, in texels: a full lane on a high-density screen.
const MAX_SIDE: usize = 1_536;
/// Textures off screen are dropped beyond this many bytes.
const MAX_TEXTURE_BYTES: usize = 24 * 1024 * 1024;
const MAX_LOADING: usize = 2;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// The thread whose messages name the images.
#[derive(Clone)]
pub struct Scope {
    pub runtime: tokio::runtime::Handle,
    pub session: Option<Arc<Session>>,
    pub thread_id: String,
    pub workspace: Option<String>,
}

enum Entry {
    Loading(AbortHandle),
    Ready { texture: TextureHandle, used: u64 },
    Failed(String),
}

struct Inner {
    scope: Option<Scope>,
    entries: HashMap<String, Entry>,
    /// Display sizes, kept after a texture is dropped so its row keeps its height.
    sizes: HashMap<String, Vec2>,
    failures: Vec<String>,
    pass: u64,
}

pub struct Images {
    inner: Arc<Mutex<Inner>>,
    permits: Arc<Semaphore>,
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every format the app shows is decoded here.
fn decode(bytes: &[u8]) -> Result<(ColorImage, Vec2), String> {
    let image = egui_extras::image::load_image_bytes(bytes).map_err(|error| error.to_string())?;
    let size = vec2(image.resolution()[0] as f32, image.resolution()[1] as f32);
    Ok((shrink(image, MAX_SIDE), size))
}

/// Averages square blocks until neither side is longer than `side`.
fn shrink(image: ColorImage, side: usize) -> ColorImage {
    let [width, height] = image.resolution();
    let step = width.max(height).div_ceil(side);
    if step <= 1 {
        return image;
    }
    let size = [width.div_ceil(step), height.div_ceil(step)];
    let mut pixels = Vec::with_capacity(size[0] * size[1]);
    for top in (0..height).step_by(step) {
        for left in (0..width).step_by(step) {
            let mut sum = [0_usize; 4];
            let mut count = 0;
            for y in top..(top + step).min(height) {
                let line = y * width;
                for pixel in &image.pixels()[line + left..line + (left + step).min(width)] {
                    for (sum, channel) in sum.iter_mut().zip(pixel.to_array()) {
                        *sum += usize::from(channel);
                    }
                    count += 1;
                }
            }
            let [r, g, b, a] = sum.map(|sum| (sum / count) as u8);
            pixels.push(Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }
    ColorImage::new(size, pixels)
}

/// The `AssetResource` behind `uri`, or `None` for one this app does not fetch.
fn resource(uri: &str, scope: &Scope) -> Option<Value> {
    if let Some(id) = uri.strip_prefix(ATTACHMENT_SCHEME) {
        return Some(json!({"_tag": "attachment", "attachmentId": id}));
    }
    let source = uri.strip_prefix(MARKDOWN_SCHEME).unwrap_or(uri);
    match classify_markdown_image_source(Some(source), scope.workspace.as_deref()) {
        MarkdownImageSource::WorkspaceFile { path, relative } => {
            let mut resource =
                json!({"_tag": "media-file", "threadId": scope.thread_id, "path": path});
            if relative {
                resource["hostOnly"] = Value::Bool(true);
            }
            Some(resource)
        }
        MarkdownImageSource::Direct { .. } | MarkdownImageSource::Blocked => None,
    }
}

fn is_ours(uri: &str) -> bool {
    [
        ATTACHMENT_SCHEME,
        MARKDOWN_SCHEME,
        "file:",
        "http:",
        "https:",
        "data:",
    ]
    .iter()
    .any(|scheme| uri.starts_with(scheme))
}

async fn fetch(
    session: &Session,
    resource: Value,
    on_size: impl FnOnce(Vec2),
) -> Result<Vec<u8>, String> {
    let created = session
        .rpc()
        .call("assets.createUrl", json!({ "resource": resource }))
        .await
        .map_err(|error| error.to_string())?;
    let side = |key: &str| created.get("imageDimensions")?.get(key)?.as_f64();
    if let (Some(width), Some(height)) = (side("width"), side("height")) {
        on_size(vec2(width as f32, height as f32));
    }
    let url = created.get("relativeUrl").and_then(Value::as_str);
    session
        .http()
        .asset(url.ok_or(UNAVAILABLE)?, MAX_FILE_BYTES, FETCH_TIMEOUT)
        .await
        .map_err(|error| error.to_string())
}

fn finish(
    inner: &Mutex<Inner>,
    ctx: &Context,
    uri: &str,
    decoded: Result<(ColorImage, Vec2), String>,
) {
    let entry = match decoded {
        Ok((image, size)) => {
            let texture = ctx.load_texture(uri, image, TextureOptions::LINEAR);
            let mut inner = lock(inner);
            inner.sizes.insert(uri.to_owned(), size);
            let used = inner.pass;
            Entry::Ready { texture, used }
        }
        Err(message) => Entry::Failed(message),
    };
    // Another thread may be open by now.
    if let Some(held) = lock(inner).entries.get_mut(uri) {
        *held = entry;
    }
    ctx.request_repaint();
}

impl Images {
    /// Images of `ctx` load through this from now on.
    pub fn install(ctx: &Context) -> Arc<Self> {
        let images = Arc::new(Self {
            inner: Arc::new(Mutex::new(Inner {
                scope: None,
                entries: HashMap::new(),
                sizes: HashMap::new(),
                failures: Vec::new(),
                pass: 0,
            })),
            permits: Arc::new(Semaphore::new(MAX_LOADING)),
        });
        ctx.add_texture_loader(Arc::clone(&images) as _);
        images
    }

    /// Sets whose images load next. Another thread drops the old ones; a new connection tries
    /// failed ones again.
    pub fn set_scope(&self, scope: Scope) {
        let mut inner = lock(&self.inner);
        let session = |scope: &Scope| scope.session.as_ref().map(Arc::as_ptr);
        match &inner.scope {
            Some(held) if held.thread_id != scope.thread_id => inner.clear(),
            Some(held) if session(held) != session(&scope) => {
                inner
                    .entries
                    .retain(|_, entry| matches!(entry, Entry::Ready { .. }));
            }
            _ => {}
        }
        inner.scope = Some(scope);
    }

    pub fn clear(&self) {
        let mut inner = lock(&self.inner);
        inner.clear();
        inner.scope = None;
    }

    /// The images that could not be shown since the last call.
    pub fn take_failures(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.inner).failures)
    }

    fn start(&self, ctx: &Context, uri: &str, scope: &Scope, session: Arc<Session>) -> Entry {
        let Some(resource) = resource(uri, scope) else {
            return Entry::Failed(UNAVAILABLE.to_owned());
        };
        let (ctx, uri) = (ctx.clone(), uri.to_owned());
        let inner: Weak<Mutex<Inner>> = Arc::downgrade(&self.inner);
        let permits = Arc::clone(&self.permits);
        let task = scope.runtime.spawn(async move {
            let Ok(_permit) = permits.acquire().await else {
                return;
            };
            let on_size = |size| {
                if let Some(inner) = inner.upgrade() {
                    lock(&inner).sizes.insert(uri.clone(), size);
                    ctx.request_repaint();
                }
            };
            let decoded = match fetch(&session, resource, on_size).await {
                Ok(bytes) => tokio::task::spawn_blocking(move || decode(&bytes))
                    .await
                    .unwrap_or_else(|error| Err(error.to_string())),
                Err(message) => Err(message),
            };
            if let Some(inner) = inner.upgrade() {
                finish(&inner, &ctx, &uri, decoded);
            }
        });
        Entry::Loading(task.abort_handle())
    }
}

impl Inner {
    fn clear(&mut self) {
        for entry in self.entries.values() {
            if let Entry::Loading(task) = entry {
                task.abort();
            }
        }
        self.entries.clear();
        self.sizes.clear();
        self.failures.clear();
    }

    fn texture_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| match entry {
                Entry::Ready { texture, .. } => texture.byte_size(),
                Entry::Loading(_) | Entry::Failed(_) => 0,
            })
            .sum()
    }

    /// Drops the textures unused for longest, but none of this frame's.
    fn evict(&mut self, limit: usize) {
        while self.texture_bytes() > limit {
            let oldest = self
                .entries
                .iter()
                .filter_map(|(uri, entry)| match entry {
                    Entry::Ready { used, .. } if *used < self.pass => Some((*used, uri.clone())),
                    _ => None,
                })
                .min();
            let Some((_, uri)) = oldest else { return };
            self.entries.remove(&uri);
        }
    }
}

impl eframe::egui::load::TextureLoader for Images {
    fn id(&self) -> &str {
        generate_loader_id!(Images)
    }

    fn load(
        &self,
        ctx: &Context,
        uri: &str,
        _options: TextureOptions,
        _hint: SizeHint,
    ) -> TextureLoadResult {
        if !is_ours(uri) {
            return Err(LoadError::NotSupported);
        }
        let mut inner = lock(&self.inner);
        if !inner.entries.contains_key(uri) {
            let ready = inner
                .scope
                .as_ref()
                .and_then(|scope| Some((scope.clone(), scope.session.clone()?)));
            if let Some((scope, session)) = ready {
                let entry = self.start(ctx, uri, &scope, session);
                inner.entries.insert(uri.to_owned(), entry);
            }
        }
        let pass = inner.pass;
        let size = inner.sizes.get(uri).copied();
        match inner.entries.get_mut(uri) {
            None | Some(Entry::Loading(_)) => Ok(TexturePoll::Pending { size }),
            Some(Entry::Ready { texture, used }) => {
                *used = pass;
                let size = size.unwrap_or_else(|| texture.resolution_vec2());
                let texture = SizedTexture::new(texture.id(), size);
                Ok(TexturePoll::Ready { texture })
            }
            Some(Entry::Failed(message)) => {
                let message = message.clone();
                if !inner.failures.iter().any(|failed| failed == uri) {
                    inner.failures.push(uri.to_owned());
                }
                Err(LoadError::Loading(message))
            }
        }
    }

    fn forget(&self, uri: &str) {
        lock(&self.inner).entries.remove(uri);
    }

    fn forget_all(&self) {
        lock(&self.inner).clear();
    }

    fn end_pass(&self, _pass_index: u64) {
        let mut inner = lock(&self.inner);
        inner.evict(MAX_TEXTURE_BYTES);
        inner.pass += 1;
    }

    fn byte_size(&self) -> usize {
        lock(&self.inner).texture_bytes()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
pub mod tests {
    use super::*;
    use eframe::egui::load::TextureLoader;

    const JPEG: &[u8] = include_bytes!("fixtures/red-16x8.jpg");
    const PNG: &[u8] = include_bytes!("fixtures/red-16x8.png");

    /// Puts a decoded file in place as if it had been fetched.
    pub fn arrive(images: &Images, ctx: &Context, uri: &str, bytes: &[u8]) {
        lock(&images.inner)
            .entries
            .insert(uri.to_owned(), Entry::Failed(String::new()));
        finish(&images.inner, ctx, uri, decode(bytes));
    }

    #[test]
    fn decodes_a_real_jpeg_and_png() {
        for bytes in [JPEG, PNG] {
            let (image, size) = decode(bytes).unwrap();
            assert_eq!((image.resolution(), size), ([16, 8], vec2(16.0, 8.0)));
            let [r, g, b, a] = image.pixels()[60].to_array();
            assert!(r.abs_diff(200) < 6 && g.abs_diff(40) < 6 && b.abs_diff(40) < 6);
            assert_eq!(a, 255);
        }
        assert!(decode(b"not an image").is_err());
    }

    #[test]
    fn shrinks_to_the_longest_side_and_averages() {
        let pixels = [Color32::BLACK, Color32::WHITE].repeat(8);
        let small = shrink(ColorImage::new([8, 2], pixels), 4);
        assert_eq!(small.resolution(), [4, 1]);
        assert_eq!(small.pixels()[0], Color32::from_gray(127));
    }

    #[test]
    fn asks_the_server_for_the_resources_the_web_app_asks_for() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let scope = Scope {
            runtime: runtime.handle().clone(),
            session: None,
            thread_id: "t".into(),
            workspace: Some("/work".into()),
        };
        assert_eq!(
            resource("ortres-attachment:a1", &scope),
            Some(json!({"_tag": "attachment", "attachmentId": "a1"}))
        );
        assert_eq!(
            resource("ortres-markdown:shots/a.png", &scope),
            Some(
                json!({"_tag": "media-file", "threadId": "t", "path": "/work/shots/a.png", "hostOnly": true})
            )
        );
        assert_eq!(
            resource("ortres-markdown:/tmp/a.png", &scope),
            Some(json!({"_tag": "media-file", "threadId": "t", "path": "/tmp/a.png"}))
        );
        assert_eq!(resource("https://example.com/a.png", &scope), None);
    }

    #[test]
    fn drops_the_oldest_textures_over_the_limit_and_keeps_their_size() {
        let ctx = Context::default();
        let images = Images::install(&ctx);
        for uri in ["ortres-attachment:a", "ortres-attachment:b"] {
            arrive(&images, &ctx, uri, PNG);
            images.end_pass(0);
        }
        let one = images.byte_size() / 2;
        lock(&images.inner).evict(one);
        let load = |uri| images.load(&ctx, uri, TextureOptions::LINEAR, SizeHint::default());
        assert!(matches!(
            load("ortres-attachment:a"),
            Ok(TexturePoll::Pending { size: Some(size) }) if size == vec2(16.0, 8.0)
        ));
        assert!(matches!(
            load("ortres-attachment:b"),
            Ok(TexturePoll::Ready { .. })
        ));
    }
}
