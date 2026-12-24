//! Cross-platform macOS Finder-style pure-SVG file & folder icon compositor.
//!
//! Instead of calling runtime macOS `NSWorkspace` APIs (which would leave
//! Windows and Linux without matching icons), every icon is rendered from
//! embedded, resolution-independent pure SVGs:
//!
//! - Every folder uses a luminous macOS Finder sky-blue gradient folder with
//!   debossed translucent-blue glyphs extracted from the Material Icon Theme
//!   folder motives (MIT).
//! - Everyday Finder file types (`file`, `disc`/`.dmg`, `zip`/`.tar.gz`, `pdf`,
//!   `image`, `video`, `audio`, `document`, `word`, `table`, `powerpoint`,
//!   `database`, `font`, `key`, `certificate`, `console`, `exe`) use bespoke
//!   pure-SVG macOS Finder artwork.
//! - All remaining developer/language icons (`.rs`, `.ts`, `.py`, `.go`,
//!   `Cargo.toml`, etc.) are cleanly composited onto a crisp macOS folded-corner
//!   white document sheet so they stay sharp at every size (14px..76px) and
//!   consistent across macOS, Windows, and Linux.

/// Render a cross-platform macOS Finder-style SVG for asset `id` (with `raw`
/// being the underlying Material Icon Theme SVG) at target square size `px`.
pub fn render_macos_svg(id: &str, raw: &[u8], px: u32) -> Vec<u8> {
    let px = px.max(1);
    if id == "folder" {
        return folder_svg(px, false, None).into_bytes();
    }
    if id == "folder-open" {
        return folder_svg(px, true, None).into_bytes();
    }
    if let Some(rest) = id.strip_prefix("folder-") {
        let open = rest.ends_with("-open");
        let motive = std::str::from_utf8(raw).ok().and_then(extract_folder_motive);
        return folder_svg(px, open, motive.as_deref()).into_bytes();
    }
    if let Some(hero) = hero_file_svg(id, px) {
        return hero.into_bytes();
    }
    if let Ok(text) = std::str::from_utf8(raw)
        && let Some((view_box, inner)) = extract_svg_inner(text)
    {
        return document_with_emblem_svg(px, &view_box, &inner).into_bytes();
    }
    blank_document_svg(px).into_bytes()
}

// ---- macOS Finder Sky-Blue Folder -------------------------------------------

fn folder_svg(px: u32, open: bool, motive_svg: Option<&str>) -> String {
    let (front_path, highlight_path, inner_lip, motive_y) = if open {
        (
            "M4.5 24.5C4.5 22 6.4 20 8.9 20H55.1C57.6 20 59.5 22 59.5 24.5L58.1 51C57.9 53.5 56 55.2 53.5 55.2H10.5C8 55.2 6.1 53.5 5.9 51Z",
            "M8.9 20.8H55.1C57.1 20.8 58.6 22.3 58.7 24.2",
            r##"<rect x="6" y="17.2" width="52" height="5" rx="2" fill="#1D6FC4" fill-opacity="0.30"/>"##,
            28,
        )
    } else {
        (
            "M4 22.8C4 20.1 6.1 18 8.8 18H55.2C57.9 18 60 20.1 60 22.8V50.6C60 53.3 57.9 55.4 55.2 55.4H8.8C6.1 55.4 4 53.3 4 50.6Z",
            "M8.8 18.8H55.2C57.5 18.8 59.2 20.5 59.2 22.8",
            r##"<rect x="6" y="16.4" width="52" height="2.8" rx="1.2" fill="#1D6FC4" fill-opacity="0.24"/>"##,
            26,
        )
    };

    let motive_layer = match motive_svg {
        Some(motive) => {
            let deboss = recolor_motive(motive, "#1463B4");
            let catchlight = recolor_motive(motive, "#DBF5FF");
            // Material folder motives sit inside x=6..16, y=5..15 of the 16x16 box.
            format!(
                r##"<svg x="19" y="{cy}" width="26" height="26" viewBox="5.5 4.8 10.8 10.8"><g fill="#DBF5FF" fill-opacity="0.46">{catchlight}</g></svg><svg x="19" y="{motive_y}" width="26" height="26" viewBox="5.5 4.8 10.8 10.8"><g fill="#1463B4" fill-opacity="0.44">{deboss}</g></svg>"##,
                cy = motive_y + 1,
            )
        }
        None => String::new(),
    };

    format!(
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
            r##"<defs>"##,
            r##"<linearGradient id="vf-fb" x1="0" y1="0" x2="0" y2="1">"##,
            r##"<stop offset="0%" stop-color="#64C4FA"/>"##,
            r##"<stop offset="100%" stop-color="#3F9FEE"/>"##,
            r##"</linearGradient>"##,
            r##"<linearGradient id="vf-ff" x1="0" y1="0" x2="0" y2="1">"##,
            r##"<stop offset="0%" stop-color="#84D8FF"/>"##,
            r##"<stop offset="36%" stop-color="#51B2F9"/>"##,
            r##"<stop offset="100%" stop-color="#2E8EE8"/>"##,
            r##"</linearGradient>"##,
            r##"</defs>"##,
            // Soft ground shadow
            r##"<rect x="6" y="53.6" width="52" height="4.4" rx="2.2" fill="#0B3360" fill-opacity="0.16"/>"##,
            // Back tab plate
            r##"<path d="M8.8 10H22.2C24.2 10 25.8 11 27.1 12.6L29.1 14.9C29.8 15.6 30.8 16 31.8 16H55.2C57.9 16 60 18.1 60 20.8V49.5C60 52.2 57.9 54.4 55.2 54.4H8.8C6.1 54.4 4 52.2 4 49.5V14.8C4 12.1 6.1 10 8.8 10Z" fill="url(#vf-fb)"/>"##,
            // Subtle tab top catch-light
            r##"<path d="M8.8 10.7H22.1C23.8 10.7 25.2 11.5 26.4 12.9" fill="none" stroke="#B6E7FF" stroke-opacity="0.6" stroke-width="1" stroke-linecap="round"/>"##,
            "{inner_lip}",
            // Front sky-blue glass pocket
            r##"<path d="{front_path}" fill="url(#vf-ff)" stroke="#247FD8" stroke-opacity="0.32" stroke-width="0.9"/>"##,
            // Crisp specular top rim
            r##"<path d="{highlight_path}" fill="none" stroke="#CFF2FF" stroke-opacity="0.82" stroke-width="1.15" stroke-linecap="round"/>"##,
            // Signature subtle Finder bottom bevel lines
            r##"<rect x="6" y="50.4" width="52" height="1" rx="0.5" fill="#1868BA" fill-opacity="0.16"/>"##,
            r##"<rect x="6" y="51.4" width="52" height="0.8" rx="0.4" fill="#B2E7FF" fill-opacity="0.28"/>"##,
            "{motive_layer}",
            r##"</svg>"##,
        ),
        px = px,
        inner_lip = inner_lip,
        front_path = front_path,
        highlight_path = highlight_path,
        motive_layer = motive_layer,
    )
}

// ---- macOS Finder Folded-Corner Document Base -------------------------------

const PAPER_DEFS: &str = concat!(
    r##"<linearGradient id="vf-paper" x1="0" y1="0" x2="0" y2="1">"##,
    r##"<stop offset="0%" stop-color="#FFFFFF"/>"##,
    r##"<stop offset="68%" stop-color="#F9FAFC"/>"##,
    r##"<stop offset="100%" stop-color="#EDF1F7"/>"##,
    r##"</linearGradient>"##,
    r##"<linearGradient id="vf-fold" x1="0" y1="1" x2="1" y2="0">"##,
    r##"<stop offset="0%" stop-color="#E7ECF4"/>"##,
    r##"<stop offset="55%" stop-color="#FFFFFF"/>"##,
    r##"<stop offset="100%" stop-color="#E4EAF2"/>"##,
    r##"</linearGradient>"##,
);

const PAPER_BODY: &str = concat!(
    r##"<rect x="11" y="57.4" width="42" height="3.6" rx="1.8" fill="#0F172A" fill-opacity="0.14"/>"##,
    r##"<path d="M13.5 4H39.5L55 19.5V55.5C55 58 53 60 50.5 60H13.5C11 60 9 58 9 55.5V8.5C9 6 11 4 13.5 4Z" fill="url(#vf-paper)" stroke="#C6CFDC" stroke-width="1.2"/>"##,
    r##"<path d="M39.5 19.5H55V23.2L39.5 19.5Z" fill="#0F172A" fill-opacity="0.075"/>"##,
    r##"<path d="M39.5 4V15.5C39.5 17.7 41.3 19.5 43.5 19.5H55Z" fill="url(#vf-fold)" stroke="#C6CFDC" stroke-width="1.1" stroke-linejoin="round"/>"##,
);

fn blank_document_svg(px: u32) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64"><defs>{PAPER_DEFS}</defs>{PAPER_BODY}</svg>"##
    )
}

fn document_with_emblem_svg(px: u32, view_box: &str, inner: &str) -> String {
    format!(
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
            r##"<defs>{defs}</defs>"##,
            r##"{body}"##,
            // Subtle top-left document header lines
            r##"<rect x="15" y="12" width="14" height="2" rx="1" fill="#CBD5E1" fill-opacity="0.65"/>"##,
            r##"<rect x="15" y="16.5" width="19" height="2" rx="1" fill="#CBD5E1" fill-opacity="0.45"/>"##,
            // Crisp developer emblem centered in the visual optical area of the sheet
            r##"<svg x="16" y="21.5" width="32" height="32" viewBox="{view_box}">{inner}</svg>"##,
            r##"</svg>"##,
        ),
        px = px,
        defs = PAPER_DEFS,
        body = PAPER_BODY,
        view_box = view_box,
        inner = inner,
    )
}

// ---- Hand-Crafted Hero macOS Finder File Icons ------------------------------

fn hero_file_svg(id: &str, px: u32) -> Option<String> {
    let svg = match id {
        "file" => blank_document_svg(px),
        // .dmg / .iso / .img — authentic macOS Finder white disk-image sheet + aluminum drive
        "disc" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-drv-top" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#EEF2F7"/>"##,
                r##"<stop offset="100%" stop-color="#C2CCD9"/>"##,
                r##"</linearGradient>"##,
                r##"<linearGradient id="vf-drv-front" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#9BA6B5"/>"##,
                r##"<stop offset="100%" stop-color="#6F7B8B"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                // Subtle drive drop shadow on paper
                r##"<ellipse cx="32" cy="48.5" rx="14.5" ry="2.6" fill="#0F172A" fill-opacity="0.14"/>"##,
                // Brushed aluminum angled top deck
                r##"<path d="M21 25.5C21.4 24.4 22.4 23.7 23.6 23.7H40.4C41.6 23.7 42.6 24.4 43 25.5L46.8 39.2H17.2Z" fill="url(#vf-drv-top)" stroke="#9AA6B6" stroke-width="0.9" stroke-linejoin="round"/>"##,
                // Soft platter reflection arc on aluminum deck
                r##"<ellipse cx="32" cy="31.5" rx="7.5" ry="3.8" fill="none" stroke="#FFFFFF" stroke-opacity="0.55" stroke-width="1.2"/>"##,
                // Front metallic drive bezel
                r##"<rect x="16.5" y="38.5" width="31" height="8.5" rx="2.6" fill="url(#vf-drv-front)" stroke="#5E6978" stroke-width="0.9"/>"##,
                // Top bevel specular highlight
                r##"<rect x="18" y="39.3" width="28" height="1" rx="0.5" fill="#E6ECF3" fill-opacity="0.65"/>"##,
                // Drive slot & Apple-blue status LED
                r##"<rect x="20.5" y="42.2" width="12" height="1.8" rx="0.9" fill="#3B4452" fill-opacity="0.72"/>"##,
                r##"<circle cx="42.5" cy="43" r="1.6" fill="#2D9CFF"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .zip / .tar / .gz / .7z / .rar — classic macOS Archive Utility metallic zipper
        "zip" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-zip" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#A8B3C2"/>"##,
                r##"<stop offset="100%" stop-color="#6A7687"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                // Vertical zipper track seam
                r##"<rect x="30.8" y="4.6" width="2.4" height="54.8" fill="#DCE3EC"/>"##,
                // Interlocking metallic teeth
                r##"<g fill="#8793A4">"##,
                r##"<rect x="28.5" y="8" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="10.8" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="28.5" y="13.6" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="16.4" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="28.5" y="19.2" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="22" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="28.5" y="24.8" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="27.6" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="28.5" y="45.8" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="48.6" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="28.5" y="51.4" width="3.3" height="2" rx="0.7"/>"##,
                r##"<rect x="32.2" y="54.2" width="3.3" height="2" rx="0.7"/>"##,
                r##"</g>"##,
                // Sculpted brushed-metal zipper slider & pull tab
                r##"<rect x="27.2" y="30" width="9.6" height="6.2" rx="2.2" fill="url(#vf-zip)" stroke="#556070" stroke-width="0.9"/>"##,
                r##"<rect x="28.4" y="35" width="7.2" height="9.4" rx="3.2" fill="url(#vf-zip)" stroke="#556070" stroke-width="0.9"/>"##,
                r##"<rect x="30.5" y="38.2" width="3" height="3.8" rx="1.4" fill="#F8FAFC"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .pdf — crisp white folded sheet with crimson PDF banner + clean red glyph & rules
        "pdf" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-pdf" x1="0" y1="0" x2="1" y2="0">"##,
                r##"<stop offset="0%" stop-color="#EF4444"/>"##,
                r##"<stop offset="100%" stop-color="#DC2626"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                // Subtle doc preview lines above & below
                r##"<rect x="15" y="12.5" width="16" height="2.2" rx="1.1" fill="#CBD5E1"/>"##,
                r##"<rect x="15" y="17.2" width="21" height="2" rx="1" fill="#E2E8F0"/>"##,
                // Crimson PDF ribbon card
                r##"<rect x="13.5" y="24" width="37" height="16.5" rx="3.6" fill="url(#vf-pdf)"/>"##,
                // Clean white vector trefoil / Acrobat-inspired ribbon inside crimson band
                r##"<path d="M23.5 36.2C25.6 32.8 28.4 28.1 30.8 27.6C32.7 27.2 33 29.8 31.8 31.6C30.4 33.7 26.8 35.4 23.5 36.2ZM31 32.8C33.8 31.6 38.4 31.3 40.2 32.6C41.4 33.5 40.3 35.1 38.2 34.8C35.8 34.5 33.1 33.6 31 32.8Z" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"##,
                // Footer document lines
                r##"<rect x="15" y="45.5" width="34" height="2.2" rx="1.1" fill="#CBD5E1"/>"##,
                r##"<rect x="15" y="50.5" width="25" height="2.2" rx="1.1" fill="#DDE4EE"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .png / .jpg / .webp / .heic / .gif — crisp white macOS photo sheet
        "image" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-sky" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#6DD0FF"/>"##,
                r##"<stop offset="100%" stop-color="#3193EC"/>"##,
                r##"</linearGradient>"##,
                r##"<clipPath id="vf-img-clip"><rect x="14.5" y="22.5" width="35" height="29" rx="3.2"/></clipPath>"##,
                r##"</defs>"##,
                r##"{body}"##,
                r##"<rect x="14.5" y="22.5" width="35" height="29" rx="3.2" fill="url(#vf-sky)"/>"##,
                r##"<g clip-path="url(#vf-img-clip)">"##,
                r##"<circle cx="24" cy="30.5" r="3.6" fill="#FFE066"/>"##,
                r##"<path d="M13 51.5L26.5 35.5L36.5 45.5L42.5 39.5L51 51.5Z" fill="#2BB673"/>"##,
                r##"<path d="M29.5 51.5L41.5 38.5L51.5 51.5Z" fill="#1F8A56"/>"##,
                r##"</g>"##,
                r##"<rect x="14.5" y="22.5" width="35" height="29" rx="3.2" fill="none" stroke="#B6C4D4" stroke-width="0.9"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .mp4 / .mov / .mkv — crisp white macOS cinema sheet
        "video" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-vid" x1="0" y1="0" x2="1" y2="1">"##,
                r##"<stop offset="0%" stop-color="#384158"/>"##,
                r##"<stop offset="100%" stop-color="#1B2030"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                r##"<rect x="14.5" y="23" width="35" height="28" rx="3.8" fill="url(#vf-vid)"/>"##,
                // Subtle film-strip sprockets
                r##"<g fill="#FFFFFF" fill-opacity="0.28">"##,
                r##"<rect x="16.5" y="26" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="16.5" y="32" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="16.5" y="38" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="16.5" y="44" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="45.1" y="26" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="45.1" y="32" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="45.1" y="38" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"<rect x="45.1" y="44" width="2.4" height="3.2" rx="0.8"/>"##,
                r##"</g>"##,
                // Luminous play triangle
                r##"<path d="M28.5 31.2C28.5 30.2 29.6 29.6 30.4 30.1L38.6 35.8C39.3 36.3 39.3 37.3 38.6 37.8L30.4 43.5C29.6 44 28.5 43.4 28.5 42.4Z" fill="#FFFFFF"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .mp3 / .wav / .flac / .m4a — crisp white sheet with Apple Music coral disc
        "audio" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-aud" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#FF6584"/>"##,
                r##"<stop offset="100%" stop-color="#FA243C"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                r##"<circle cx="32" cy="37" r="13.5" fill="url(#vf-aud)"/>"##,
                r##"<path d="M36.8 29.2L29.6 30.9C29.1 31 28.8 31.5 28.8 32V39.3C28.2 39 27.4 38.9 26.6 39.2C25.3 39.6 24.5 40.8 24.8 41.9C25.2 43 26.5 43.5 27.8 43.1C29 42.7 29.8 41.7 29.8 40.7V34.1L35.8 32.7V37.6C35.2 37.3 34.4 37.2 33.6 37.5C32.3 37.9 31.5 39.1 31.8 40.2C32.2 41.3 33.5 41.8 34.8 41.4C36 41 36.8 40 36.8 39V29.2Z" fill="#FFFFFF"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .txt / .rtf — clean macOS Finder folded text document
        "document" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}</defs>"##,
                r##"{body}"##,
                r##"<rect x="15.5" y="13" width="17" height="2.6" rx="1.3" fill="#94A3B8"/>"##,
                r##"<rect x="15.5" y="23" width="33" height="2.4" rx="1.2" fill="#CBD5E1"/>"##,
                r##"<rect x="15.5" y="29" width="33" height="2.4" rx="1.2" fill="#CBD5E1"/>"##,
                r##"<rect x="15.5" y="35" width="30" height="2.4" rx="1.2" fill="#CBD5E1"/>"##,
                r##"<rect x="15.5" y="41" width="33" height="2.4" rx="1.2" fill="#CBD5E1"/>"##,
                r##"<rect x="15.5" y="47" width="22" height="2.4" rx="1.2" fill="#CBD5E1"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .doc / .docx / .pages — crisp white sheet with royal blue document header
        "word" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}</defs>"##,
                r##"{body}"##,
                r##"<rect x="15.5" y="23" width="33" height="7" rx="2.2" fill="#2563EB"/>"##,
                r##"<rect x="15.5" y="34" width="33" height="2.4" rx="1.2" fill="#93C5FD"/>"##,
                r##"<rect x="15.5" y="39.5" width="33" height="2.4" rx="1.2" fill="#BFDBFE"/>"##,
                r##"<rect x="15.5" y="45" width="24" height="2.4" rx="1.2" fill="#BFDBFE"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .csv / .xls / .xlsx / .numbers — crisp white sheet with emerald spreadsheet grid
        "table" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}</defs>"##,
                r##"{body}"##,
                r##"<rect x="15.5" y="23.5" width="33" height="6.2" rx="1.8" fill="#16A34A"/>"##,
                r##"<rect x="15.5" y="31.5" width="10" height="5.2" rx="1.2" fill="#BBF7D0"/>"##,
                r##"<rect x="27" y="31.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"<rect x="38.5" y="31.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"<rect x="15.5" y="38.5" width="10" height="5.2" rx="1.2" fill="#BBF7D0"/>"##,
                r##"<rect x="27" y="38.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"<rect x="38.5" y="38.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"<rect x="15.5" y="45.5" width="10" height="5.2" rx="1.2" fill="#BBF7D0"/>"##,
                r##"<rect x="27" y="45.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"<rect x="38.5" y="45.5" width="10" height="5.2" rx="1.2" fill="#DCFCE7"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .ppt / .pptx / .key — crisp white sheet with warm orange slide chart
        "powerpoint" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}</defs>"##,
                r##"{body}"##,
                r##"<rect x="15.5" y="23.5" width="33" height="23" rx="3" fill="#FFF7ED" stroke="#FDBA74" stroke-width="1.2"/>"##,
                r##"<rect x="20" y="36" width="5" height="7" rx="1.2" fill="#FB923C"/>"##,
                r##"<rect x="27.5" y="31" width="5" height="12" rx="1.2" fill="#F97316"/>"##,
                r##"<rect x="35" y="27.5" width="5" height="15.5" rx="1.2" fill="#EA580C"/>"##,
                r##"<rect x="24" y="49.5" width="16" height="2.2" rx="1.1" fill="#FDBA74"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .db / .sqlite / .sql — crisp white sheet with blue-indigo database cylinder
        "database" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-db" x1="0" y1="0" x2="1" y2="0">"##,
                r##"<stop offset="0%" stop-color="#3B82F6"/>"##,
                r##"<stop offset="100%" stop-color="#6366F1"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                r##"<path d="M20 29V45.5C20 48.2 25.4 50.4 32 50.4C38.6 50.4 44 48.2 44 45.5V29Z" fill="url(#vf-db)"/>"##,
                r##"<ellipse cx="32" cy="29" rx="12" ry="4.4" fill="#93C5FD"/>"##,
                r##"<path d="M20 35C20 37.4 25.4 39.4 32 39.4C38.6 39.4 44 37.4 44 35" fill="none" stroke="#FFFFFF" stroke-opacity="0.55" stroke-width="1.4"/>"##,
                r##"<path d="M20 40.8C20 43.2 25.4 45.2 32 45.2C38.6 45.2 44 43.2 44 40.8" fill="none" stroke="#FFFFFF" stroke-opacity="0.55" stroke-width="1.4"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .ttf / .otf / .woff — crisp white sheet with geometric Aa specimen
        "font" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}</defs>"##,
                r##"{body}"##,
                r##"<path d="M20 46L26.5 26H30L36.5 46H33.2L31.7 41H24.8L23.3 46ZM25.6 38.2H30.9L28.25 29.6Z" fill="#334155"/>"##,
                r##"<path d="M44.5 46V43.8C43.6 45.3 42.1 46.3 40.2 46.3C37.4 46.3 35.6 44.6 35.6 42.1C35.6 39.4 37.6 37.8 41.2 37.6L44.3 37.4V36.4C44.3 34.7 43.2 33.7 41.3 33.7C39.6 33.7 38.6 34.5 38.3 35.8H35.6C35.9 33 38.1 31.3 41.4 31.3C45.1 31.3 47.2 33.2 47.2 36.4V46ZM44.3 39.6L41.5 39.8C39.4 40 38.4 40.7 38.4 42C38.4 43.3 39.4 44.1 41 44.1C42.9 44.1 44.3 42.7 44.3 40.8Z" fill="#64748B"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .p12 / .p8 / .pem / .cer / .key — crisp white sheet with macOS Keychain gold key
        "key" | "certificate" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>{defs}"##,
                r##"<linearGradient id="vf-key" x1="0" y1="0" x2="1" y2="1">"##,
                r##"<stop offset="0%" stop-color="#FBBF24"/>"##,
                r##"<stop offset="100%" stop-color="#D97706"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"{body}"##,
                r##"<path d="M25.5 29C21.4 29 18 32.4 18 36.5C18 40.6 21.4 44 25.5 44C28.8 44 31.6 41.8 32.6 38.8H38.5V42.5H42.2V38.8H44.5V41.5H47.5V34.2H32.6C31.6 31.2 28.8 29 25.5 29ZM25.5 39.5C23.8 39.5 22.5 38.2 22.5 36.5C22.5 34.8 23.8 33.5 25.5 33.5C27.2 33.5 28.5 34.8 28.5 36.5C28.5 38.2 27.2 39.5 25.5 39.5Z" fill="url(#vf-key)"/>"##,
                r##"</svg>"##,
            ),
            px = px,
            defs = PAPER_DEFS,
            body = PAPER_BODY,
        ),
        // .sh / .zsh / .bash / .exe / .bin — iconic macOS obsidian Unix executable card
        "console" | "exe" => format!(
            concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="0 0 64 64">"##,
                r##"<defs>"##,
                r##"<linearGradient id="vf-exec" x1="0" y1="0" x2="0" y2="1">"##,
                r##"<stop offset="0%" stop-color="#3A414E"/>"##,
                r##"<stop offset="100%" stop-color="#1E232C"/>"##,
                r##"</linearGradient>"##,
                r##"</defs>"##,
                r##"<rect x="8" y="55" width="48" height="4" rx="2" fill="#0F172A" fill-opacity="0.22"/>"##,
                r##"<rect x="6" y="10" width="52" height="46" rx="8.5" fill="url(#vf-exec)" stroke="#555F70" stroke-width="1.2"/>"##,
                r##"<path d="M14 11.2H50C53.6 11.2 56.8 14.2 56.8 18" fill="none" stroke="#FFFFFF" stroke-opacity="0.18" stroke-width="1.1" stroke-linecap="round"/>"##,
                r##"<path d="M17.5 24.5L26 32L17.5 39.5" fill="none" stroke="#34D399" stroke-width="3.4" stroke-linecap="round" stroke-linejoin="round"/>"##,
                r##"<rect x="29.5" y="37.2" width="14" height="3.2" rx="1.6" fill="#34D399"/>"##,
                r##"</svg>"##,
            ),
            px = px,
        ),
        _ => return None,
    };
    Some(svg)
}

// ---- Pure SVG fragment helpers ----------------------------------------------

/// Extract the `<svg>` root's `viewBox` and inner XML children.
fn extract_svg_inner(svg: &str) -> Option<(String, String)> {
    let start = svg.find("<svg")?;
    let open_end = svg[start..].find('>')? + start;
    let open_tag = &svg[start..open_end];
    let view_box = extract_attr(open_tag, "viewBox").unwrap_or_else(|| "0 0 32 32".to_string());
    let close_start = svg.rfind("</svg>")?;
    if close_start <= open_end + 1 {
        return None;
    }
    Some((view_box, svg[open_end + 1..close_start].to_string()))
}

/// Extract everything inside a Material folder SVG *after* `<path id="folder" .../>`.
fn extract_folder_motive(svg: &str) -> Option<String> {
    let (_, inner) = extract_svg_inner(svg)?;
    let folder_pos = inner.find(r##"id="folder""##)?;
    let path_end = inner[folder_pos..].find("/>")? + folder_pos + 2;
    let rest = inner[path_end..].trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let val_start = pos + needle.len();
            if let Some(end) = tag[val_start..].find(quote) {
                return Some(tag[val_start..val_start + end].to_string());
            }
        }
    }
    None
}

/// Replace explicit `fill="..."` and `stroke="..."` attributes (except `"none"`)
/// on a Material folder motive fragment so it adopts the macOS Finder deboss tint.
fn recolor_motive(fragment: &str, color: &str) -> String {
    let mut out = replace_paint_attr(fragment, "fill", color);
    out = replace_paint_attr(&out, "stroke", color);
    out
}

fn replace_paint_attr(input: &str, attr: &str, color: &str) -> String {
    let needle = format!(r##"{attr}=""##);
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(&needle) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + needle.len()..];
        let Some(end) = after.find('"') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let value = &after[..end];
        if value.eq_ignore_ascii_case("none") {
            out.push_str(&needle);
            out.push_str(value);
            out.push('"');
        } else {
            out.push_str(&needle);
            out.push_str(color);
            out.push('"');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_icons_data::ASSETS;

    #[test]
    fn default_and_open_folders_render_sky_blue_macos_svg_at_requested_size() {
        let closed = String::from_utf8(render_macos_svg("folder", b"", 64)).unwrap();
        assert!(closed.starts_with(r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64""##));
        assert!(closed.contains("vf-ff"));
        assert!(closed.ends_with("</svg>"));

        let open = String::from_utf8(render_macos_svg("folder-open", b"", 32)).unwrap();
        assert!(open.contains(r##"width="32" height="32""##));
        assert_ne!(closed, open);
    }

    #[test]
    fn special_folder_extracts_and_debosses_motive_onto_blue_folder() {
        let sample = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path id="folder" fill="#4caf50" d="M0 0"/><path id="motive" fill="#c8e6c9" d="M8 8h4v4H8z"/></svg>"##;
        let out = String::from_utf8(render_macos_svg("folder-src", sample, 64)).unwrap();
        assert!(!out.contains("#4caf50"), "original Material folder color must be replaced");
        assert!(!out.contains("#c8e6c9"), "motive fill must be recolored to macOS deboss blue");
        assert!(out.contains("#1463B4"));
        assert!(out.contains("M8 8h4v4H8z"));
    }

    #[test]
    fn hero_file_icons_render_custom_macos_artwork() {
        for id in ["file", "disc", "zip", "pdf", "image", "video", "audio", "console"] {
            let out = String::from_utf8(render_macos_svg(id, b"", 58)).unwrap();
            assert!(out.contains(r##"width="58" height="58""##), "{id}");
            assert!(out.ends_with("</svg>"), "{id}");
        }
        let dmg = String::from_utf8(render_macos_svg("disc", b"", 64)).unwrap();
        assert!(dmg.contains("vf-drv-top"));
        let zip = String::from_utf8(render_macos_svg("zip", b"", 64)).unwrap();
        assert!(zip.contains("vf-zip"));
    }

    #[test]
    fn developer_file_icons_are_wrapped_onto_folded_document_sheet() {
        let rust = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path fill="#ff7043" d="M1 1h30v30H1z"/></svg>"##;
        let out = String::from_utf8(render_macos_svg("rust", rust, 64)).unwrap();
        assert!(out.contains("vf-paper"));
        assert!(out.contains(r##"viewBox="0 0 32 32""##));
        assert!(out.contains("#ff7043"));
    }

    #[test]
    fn recolor_preserves_none_paints_and_replaces_colors() {
        let input = r##"<path fill="none" stroke="#ff0000"/><path fill="#00ff00"/>"##;
        let out = recolor_motive(input, "#1463B4");
        assert!(out.contains(r##"fill="none""##));
        assert!(out.contains(r##"stroke="#1463B4""##));
        assert!(out.contains(r##"fill="#1463B4""##));
    }

    #[test]
    fn every_embedded_asset_renders_well_formed_macos_svg() {
        for (id, raw) in ASSETS {
            let bytes = render_macos_svg(id, raw, 64);
            let text = std::str::from_utf8(&bytes).expect("utf-8 svg");
            assert!(text.starts_with("<svg "), "missing <svg> start for {id}");
            assert!(text.ends_with("</svg>"), "missing </svg> end for {id}");
            assert!(text.contains(r##"width="64" height="64""##), "missing size for {id}");
        }
    }
}
