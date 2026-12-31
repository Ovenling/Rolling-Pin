pub(super) use rolling_pin_core::reference::ReferenceView;
use rolling_pin_render::Image;

#[derive(Clone, Copy)]
pub(super) struct ViewedImage<'a> {
    pub(super) source: &'a Image,
    pub(super) view: ReferenceView,
}

impl<'a> ViewedImage<'a> {
    pub(super) fn width(self) -> u32 {
        self.view.dimensions().0
    }
    pub(super) fn height(self) -> u32 {
        self.view.dimensions().1
    }
    #[inline]
    pub(super) fn pixel(self, x: u32, y: u32) -> &'a [u8] {
        let (x, y) = self.view.source_pixel(x, y);
        let offset = (y as usize * self.source.width() as usize + x as usize) * 4;
        &self.source.as_rgba()[offset..offset + 4]
    }
}
