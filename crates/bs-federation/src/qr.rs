//! Terminal QR code rendering for `bot-swarm-daemon pair` (`T8.2`, `T8.4`).

use crate::error::{FederationError, Result};
use qrcode::{Color, EcLevel, QrCode};

/// Quiet-zone width in modules around the code.
pub const QR_QUIET_ZONE: usize = 2;

/// Renders `data` as a QR code made of Unicode half blocks, two module rows per text line.
///
/// Light modules (and the quiet zone) are drawn with ink and dark modules are left blank, the
/// way `qrencode -t UTF8` does, so the code reads correctly on the usual light-on-dark
/// terminal. Every line has the same width: `width + 2 * QR_QUIET_ZONE` characters.
pub fn render_terminal_qr(data: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::M)
        .map_err(|err| FederationError::InvalidPairingTicket(format!("QR encode: {err}")))?;
    let width = code.width();
    let colors = code.to_colors();
    let size = width + 2 * QR_QUIET_ZONE;
    let dark = |x: usize, y: usize| -> bool {
        if x < QR_QUIET_ZONE || y < QR_QUIET_ZONE {
            return false;
        }
        let (mx, my) = (x - QR_QUIET_ZONE, y - QR_QUIET_ZONE);
        mx < width && my < width && colors[my * width + mx] == Color::Dark
    };

    let mut lines = Vec::with_capacity(size.div_ceil(2));
    for y in (0..size).step_by(2) {
        let mut line = String::with_capacity(size * 3);
        for x in 0..size {
            let top_light = !dark(x, y);
            // Past the last row is quiet zone (light).
            let bottom_light = y + 1 >= size || !dark(x, y + 1);
            line.push(match (top_light, bottom_light) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns the rendered text back into a pixel bitmap (ink = light) and decodes it.
    fn decode_rendered(rendered: &str) -> Option<String> {
        const SCALE: usize = 4;
        let rows: Vec<Vec<char>> = rendered.lines().map(|l| l.chars().collect()).collect();
        let cols = rows.first()?.len();
        // Each character holds two modules stacked vertically.
        let modules_h = rows.len() * 2;
        let is_dark = |mx: usize, my: usize| -> bool {
            let ch = rows[my / 2][mx];
            let top = my.is_multiple_of(2);
            match ch {
                '█' => false,
                ' ' => true,
                '▀' => !top,
                '▄' => top,
                _ => false,
            }
        };
        // Extra light border so the decoder sees a clean quiet zone.
        let pad = 4 * SCALE;
        let w = cols * SCALE + 2 * pad;
        let h = modules_h * SCALE + 2 * pad;
        let mut img = rqrr::PreparedImage::prepare_from_bitmap(w, h, |x, y| {
            if x < pad || y < pad || x >= w - pad || y >= h - pad {
                return false;
            }
            is_dark((x - pad) / SCALE, (y - pad) / SCALE)
        });
        let grids = img.detect_grids();
        let (_, content) = grids.first()?.decode().ok()?;
        Some(content)
    }

    #[test]
    fn terminal_qr_decodes_back_to_the_pairing_uri() -> anyhow::Result<()> {
        let uri = "bspair://192.168.1.25:9443?fp=3f2a9c0d1e4b5a6978877665544332211ffeeddccbbaa99887766554433221100&secret=AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdE&exp=1764470300000";
        let rendered = render_terminal_qr(uri)?;
        let lines: Vec<&str> = rendered.lines().collect();
        let width = lines[0].chars().count();
        assert!(lines.iter().all(|l| l.chars().count() == width));
        // Version 1 is 21 modules; each version adds 4.
        let modules = width - 2 * QR_QUIET_ZONE;
        assert!(modules >= 21 && (modules - 21).is_multiple_of(4));
        assert_eq!(lines.len(), width.div_ceil(2));
        assert_eq!(decode_rendered(&rendered).as_deref(), Some(uri));
        // Deterministic for the same input.
        assert_eq!(render_terminal_qr(uri)?, rendered);
        Ok(())
    }
}
