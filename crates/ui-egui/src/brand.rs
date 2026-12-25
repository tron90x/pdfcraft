//! The PdfCraft app icon (MIT OR Apache-2.0), used in place of the ArtCraft trademark assets
//! removed in this fork per `LICENSE-brand.txt`.

use craft::ui::contract::Show as _;
use craft::ui::display::{Picture, PictureSize};

const MARK: &[u8] = include_bytes!("../../../assets/app-icon/pdfcraft.svg");

/// The square PdfCraft mark at `size`.
pub(crate) fn mark(ui: &mut egui::Ui, size: PictureSize) {
    let _ = Picture::svg("PdfCraft".to_string(), MARK).extent(size).show(ui);
}
