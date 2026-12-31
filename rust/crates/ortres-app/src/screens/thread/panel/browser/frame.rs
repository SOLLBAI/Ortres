//! A streamed picture: decoded away from the window's thread, only the newest kept, and the one it
//! replaces freed on the GPU.

use std::sync::Arc;

use gpui_kit::*;

/// Decodes a JPEG frame. It takes a while, so it runs on the background executor.
pub fn decode(bytes: Vec<u8>, renderer: SvgRenderer) -> Option<Arc<RenderImage>> {
    Image::from_bytes(ImageFormat::Jpeg, bytes)
        .to_image_data(renderer)
        .ok()
}

/// The newest frame.
#[derive(Default)]
pub struct Picture(Option<Arc<RenderImage>>);

impl Picture {
    pub fn image(&self) -> Option<Arc<RenderImage>> {
        self.0.clone()
    }

    pub fn size(&self) -> Option<(f32, f32)> {
        let size = self.0.as_ref()?.size(0);
        Some((size.width.0 as f32, size.height.0 as f32))
    }

    pub fn replace(&mut self, image: Arc<RenderImage>, cx: &mut App) {
        if let Some(old) = self.0.replace(image) {
            cx.drop_image(old, None);
        }
    }

    pub fn clear(&mut self, cx: &mut App) {
        if let Some(old) = self.0.take() {
            cx.drop_image(old, None);
        }
    }
}
