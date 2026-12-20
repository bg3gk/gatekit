use super::*;
use std::collections::VecDeque;

type IconKey = (String, String, u64);
type Icon = Result<Arc<RenderImage>, ImageCacheError>;

#[derive(Default)]
struct Recent(VecDeque<IconKey>);
impl Global for Recent {}

struct Monogram;
impl Asset for Monogram {
    type Source = IconKey;
    type Output = Icon;

    fn load(source: IconKey, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        rasterize(source)
    }
}

async fn rasterize((name, id, seed): IconKey) -> Icon {
    let pixels =
        gatekit_manager::avatar(&name, &id, seed).map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    let mut small =
        image::imageops::resize(&pixels, 108, 108, image::imageops::FilterType::Triangle);
    for pixel in small.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(small)])))
}

pub(super) fn generated_icon(key: &IconKey, w: &mut Window, cx: &mut App) -> Option<Icon> {
    let recent = &mut cx.default_global::<Recent>().0;
    if let Some(index) = recent.iter().position(|k| k == key) {
        recent.remove(index);
    }
    recent.push_front(key.clone());
    if recent.len() > 128
        && let Some(old) = recent.pop_back()
    {
        if let Some(Ok(image)) = cx.fetch_asset::<Monogram>(&old) {
            cx.drop_image(image, Some(w));
        }
        cx.remove_asset::<Monogram>(&old);
    }
    w.use_asset::<Monogram>(key, cx)
}
