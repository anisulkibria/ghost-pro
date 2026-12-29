//! Shared HTML and styling for the Vuuut Pro panels. Material 3 controls sit
//! on the tinted glass surfaces used by the Vuuut admin.
//!
//! ## Why functions and not templates
//!
//! No template engine. Plain functions returning `String` buy two things worth
//! more than template syntax here: every value that reaches the page passes
//! through [`esc`] on its way, visibly, at the call site; and a missing or
//! renamed field is a compile error rather than a blank space in a rendered
//! page.
//!
//! The one rule that must never be broken: **every** interpolation of data
//! that did not come from this file goes through [`esc`], or through [`attr`]
//! inside an attribute. A customer controls their site's title, their name,
//! their domain; an operator reading the console must not be able to be
//! attacked by a customer's choice of site title.
//!
//! ## Why there is no JavaScript
//!
//! Every page this crate serves is sent with `default-src 'none'` (see
//! [`crate::reply`]), which blocks inline event handlers as surely as it
//! blocks a `<script>` element. That is a security property worth keeping, so
//! the design system is built to need no script at all:
//!
//! * the appearance switcher is three one-button forms posting to
//!   `/appearance`, and the chosen scheme is rendered into the `<html>` class
//!   server-side — `system` resolves in CSS, through a media query;
//! * a destructive action's confirmation is a `<details>` popover holding the
//!   real submit button, so nothing happens on the first click;
//! * menus, tabs and switches are `<details>`, `:checked` and `:has()`.
//!
//! The visual language — the tonal palette, 999px buttons, 24px cards, 40px
//! tinted leading icons, the outlined floating-label field, the nav rail — is
//! the one in `crates/vuuut-admin-ui/src/lib.rs`, so moving between the
//! platform dashboard and a site's own admin does not feel like two products.

// ---------------------------------------------------------------------------
// Escaping
// ---------------------------------------------------------------------------

/// Escape text for HTML body content.
///
/// All five of these matter. `<` and `>` end and open tags; `&` would
/// otherwise let a customer write their own entities; and both quote
/// characters escape an attribute value, which is why this is also safe to use
/// inside one.
pub fn esc(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escape for an attribute value. Same rules; named separately so a reader can
/// see which context a call site is in.
pub fn attr(input: &str) -> String {
    esc(input)
}

/// `checked`/`selected`-style attribute, or nothing.
pub fn flag(name: &str, on: bool) -> String {
    if on {
        format!(" {name}")
    } else {
        String::new()
    }
}

/// Percent-encode for a query string value.
pub fn urlencode(input: &str) -> String {
    use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
    utf8_percent_encode(input, NON_ALPHANUMERIC).to_string()
}

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

/// Inline 24dp Material Design icons (outlined style, strokeless fill paths).
///
/// Inline rather than a sprite or a font: the pages carry one stylesheet and
/// no other sub-resource, which is what lets the Content-Security-Policy stay
/// at `default-src 'none'`.
fn icon(name: &str) -> &'static str {
    match name {
        "sites" => r#"<path d="M4 6h16v2H4V6zm0 5h16v2H4v-2zm0 5h10v2H4v-2z"/><path d="M19 3H5c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zm0 16H5V5h14v14z"/>"#,
        "globe" => r#"<path d="M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zm6.93 6h-2.95c-.32-1.25-.78-2.45-1.38-3.56 1.84.63 3.37 1.91 4.33 3.56zM12 4.04c.83 1.2 1.48 2.53 1.91 3.96h-3.82c.43-1.43 1.08-2.76 1.91-3.96zM4.26 14C4.1 13.36 4 12.69 4 12s.1-1.36.26-2h3.38c-.08.66-.14 1.32-.14 2 0 .68.06 1.34.14 2H4.26zm.82 2h2.95c.32 1.25.78 2.45 1.38 3.56-1.84-.63-3.37-1.9-4.33-3.56zm2.95-8H5.08c.96-1.66 2.49-2.93 4.33-3.56C8.81 5.55 8.35 6.75 8.03 8zM12 19.96c-.83-1.2-1.48-2.53-1.91-3.96h3.82c-.43 1.43-1.08 2.76-1.91 3.96zM14.34 14H9.66c-.09-.66-.16-1.32-.16-2 0-.68.07-1.35.16-2h4.68c.09.65.16 1.32.16 2 0 .68-.07 1.34-.16 2zm.25 5.56c.6-1.11 1.06-2.31 1.38-3.56h2.95c-.96 1.65-2.49 2.93-4.33 3.56zM16.36 14c.08-.66.14-1.32.14-2 0-.68-.06-1.34-.14-2h3.38c.16.64.26 1.31.26 2s-.1 1.36-.26 2h-3.38z"/>"#,
        "billing" => r#"<path d="M20 4H4c-1.11 0-2 .89-2 2v12c0 1.11.89 2 2 2h16c1.11 0 2-.89 2-2V6c0-1.11-.89-2-2-2zm0 14H4v-6h16v6zm0-10H4V6h16v2z"/>"#,
        "person" => r#"<path d="M12 12c2.21 0 4-1.79 4-4s-1.79-4-4-4-4 1.79-4 4 1.79 4 4 4zm0 2c-2.67 0-8 1.34-8 4v2h16v-2c0-2.66-5.33-4-8-4z"/>"#,
        "chart" => r#"<path d="M5 9.2h3V19H5V9.2zm5.6-4.2h2.8v14h-2.8V5zm5.6 8H19v6h-2.8v-6z"/>"#,
        "speed" => r#"<path d="m20.38 8.57-1.23 1.85a8 8 0 0 1-.22 7.58H5.07A8 8 0 0 1 15.58 6.85l1.85-1.23A10 10 0 0 0 3.35 19a2 2 0 0 0 1.72 1h13.85a2 2 0 0 0 1.74-1 10 10 0 0 0-.27-10.44zm-9.79 6.84a2 2 0 0 0 2.83 0l5.66-8.49-8.49 5.66a2 2 0 0 0 0 2.83z"/>"#,
        "people" => r#"<path d="M16 11c1.66 0 2.99-1.34 2.99-3S17.66 5 16 5c-1.66 0-3 1.34-3 3s1.34 3 3 3zm-8 0c1.66 0 2.99-1.34 2.99-3S9.66 5 8 5C6.34 5 5 6.34 5 8s1.34 3 3 3zm0 2c-2.33 0-7 1.17-7 3.5V19h14v-2.5c0-2.33-4.67-3.5-7-3.5zm8 0c-.29 0-.62.02-.97.05 1.16.84 1.97 1.97 1.97 3.45V19h6v-2.5c0-2.33-4.67-3.5-7-3.5z"/>"#,
        "settings" => r#"<path d="M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58c.18-.14.23-.41.12-.61l-1.92-3.32c-.12-.22-.37-.29-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54c-.04-.24-.24-.41-.48-.41h-3.84c-.24 0-.43.17-.47.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96c-.22-.08-.47 0-.59.22L2.74 8.87c-.12.21-.08.47.12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58c-.18.14-.23.41-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.47-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32c.12-.22.07-.47-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z"/>"#,
        "shield" => r#"<path d="M12 1 3 5v6c0 5.55 3.84 10.74 9 12 5.16-1.26 9-6.45 9-12V5l-9-4zm0 10.99h7c-.53 4.12-3.28 7.79-7 8.94V12H5V6.3l7-3.11v8.8z"/>"#,
        "history" => r#"<path d="M13 3a9 9 0 0 0-9 9H1l3.89 3.89.07.14L8.99 12H6c0-3.87 3.13-7 7-7s7 3.13 7 7-3.13 7-7 7c-1.93 0-3.68-.79-4.94-2.06l-1.42 1.42A8.954 8.954 0 0 0 13 21a9 9 0 0 0 0-18zm-1 5v5l4.28 2.54.72-1.21-3.5-2.08V8H12z"/>"#,
        "palette" => r#"<path d="M12 3a9 9 0 0 0 0 18c.83 0 1.5-.67 1.5-1.5 0-.39-.15-.74-.39-1.01-.23-.26-.38-.61-.38-.99 0-.83.67-1.5 1.5-1.5H16c2.76 0 5-2.24 5-5 0-4.42-4.03-8-9-8zm-5.5 9a1.5 1.5 0 1 1 0-3 1.5 1.5 0 0 1 0 3zm3-4a1.5 1.5 0 1 1 0-3 1.5 1.5 0 0 1 0 3zm5 0a1.5 1.5 0 1 1 0-3 1.5 1.5 0 0 1 0 3zm3 4a1.5 1.5 0 1 1 0-3 1.5 1.5 0 0 1 0 3z"/>"#,
        "add" => r#"<path d="M19 13h-6v6h-2v-6H5v-2h6V5h2v6h6v2z"/>"#,
        "open" => r#"<path d="M19 19H5V5h7V3H5c-1.11 0-2 .9-2 2v14c0 1.1.89 2 2 2h14c1.1 0 2-.9 2-2v-7h-2v7zM14 3v2h3.59l-9.83 9.83 1.41 1.41L19 6.41V10h2V3h-7z"/>"#,
        "logout" => r#"<path d="M17 7l-1.41 1.41L18.17 11H8v2h10.17l-2.58 2.58L17 17l5-5zM4 5h8V3H4c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h8v-2H4V5z"/>"#,
        "delete" => r#"<path d="M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z"/>"#,
        "restart" => r#"<path d="M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z"/>"#,
        "stop" => r#"<path d="M6 6h12v12H6z"/>"#,
        "archive" => r#"<path d="M20.54 5.23l-1.39-1.68C18.88 3.21 18.47 3 18 3H6c-.47 0-.88.21-1.16.55L3.46 5.23C3.17 5.57 3 6.02 3 6.5V19c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V6.5c0-.48-.17-.93-.46-1.27zM12 17.5L6.5 12H10v-2h4v2h3.5L12 17.5zM5.12 5l.81-1h12l.94 1H5.12z"/>"#,
        "download" => r#"<path d="M19 9h-4V3H9v6H5l7 7 7-7zM5 18v2h14v-2H5z"/>"#,
        "upload" => r#"<path d="M9 16h6v-6h4l-7-7-7 7h4v6zm-4 2h14v2H5v-2z"/>"#,
        "check" => r#"<path d="M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z"/>"#,
        "chevron" => r#"<path d="M10 6L8.59 7.41 13.17 12l-4.58 4.59L10 18l6-6z"/>"#,
        "down" => r#"<path d="M7.41 8.59L12 13.17l4.59-4.58L18 10l-6 6-6-6z"/>"#,
        "search" => r#"<path d="M15.5 14h-.79l-.28-.27C15.41 12.59 16 11.11 16 9.5 16 5.91 13.09 3 9.5 3S3 5.91 3 9.5 5.91 16 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z"/>"#,
        "mail" => r#"<path d="M20 4H4c-1.1 0-1.99.9-1.99 2L2 18c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zm0 4l-8 5-8-5V6l8 5 8-5v2z"/>"#,
        "lock" => r#"<path d="M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1s3.1 1.39 3.1 3.1v2z"/>"#,
        "warn" => r#"<path d="M1 21h22L12 2 1 21zm12-3h-2v-2h2v2zm0-4h-2v-4h2v4z"/>"#,
        "info" => r#"<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z"/>"#,
        "help" => r#"<path d="M11 18h2v-2h-2v2zm1-16C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm0 18c-4.41 0-8-3.59-8-8s3.59-8 8-8 8 3.59 8 8-3.59 8-8 8zm0-14c-2.21 0-4 1.79-4 4h2c0-1.1.9-2 2-2s2 .9 2 2c0 2-3 1.75-3 5h2c0-2.25 3-2.5 3-5 0-2.21-1.79-4-4-4z"/>"#,
        "swap" => r#"<path d="M6.99 11 3 15l3.99 4v-3H14v-2H6.99v-3zM21 9l-3.99-4v3H10v2h7.01v3L21 9z"/>"#,
        "bell" => r#"<path d="M12 22c1.1 0 2-.9 2-2h-4c0 1.1.89 2 2 2zm6-6v-5c0-3.07-1.64-5.64-4.5-6.32V4c0-.83-.67-1.5-1.5-1.5s-1.5.67-1.5 1.5v.68C7.63 5.36 6 7.92 6 11v5l-2 2v1h16v-1l-2-2z"/>"#,
        "grid" => r#"<path d="M4 4h7v7H4V4zm9 0h7v7h-7V4zM4 13h7v7H4v-7zm9 0h7v7h-7v-7z"/>"#,
        "tag" => r#"<path d="m21.41 11.58-9-9C12.05 2.22 11.55 2 11 2H4c-1.1 0-2 .9-2 2v7c0 .55.22 1.05.59 1.42l9 9c.36.36.86.58 1.41.58s1.05-.22 1.41-.59l7-7c.37-.36.59-.86.59-1.41s-.23-1.06-.59-1.42zM5.5 7C4.67 7 4 6.33 4 5.5S4.67 4 5.5 4 7 4.67 7 5.5 6.33 7 5.5 7z"/>"#,
        "pulse" => r#"<path d="M3 13h4.2l2.3-6.2 4 11 2.6-6.3h.5L18 13h3v-2h-2l-2-2.6-2.3 5.6L10 3 5.8 11H3v2z"/>"#,
        "code" => r#"<path d="M9.4 16.6 4.8 12l4.6-4.6L8 6l-6 6 6 6 1.4-1.4zm5.2 0 4.6-4.6-4.6-4.6L16 6l6 6-6 6-1.4-1.4z"/>"#,
        "vuuut" => r#"<path d="M12 2a8 8 0 0 0-8 8v10.6c0 .7.85 1.05 1.35.55l1.9-1.9 2.2 2.2c.3.3.78.3 1.08 0L12 20l1.47 1.45c.3.3.78.3 1.08 0l2.2-2.2 1.9 1.9c.5.5 1.35.15 1.35-.55V10a8 8 0 0 0-8-8zm-3 8.5A1.5 1.5 0 1 1 10.5 9 1.5 1.5 0 0 1 9 10.5zm6 0A1.5 1.5 0 1 1 16.5 9 1.5 1.5 0 0 1 15 10.5z"/>"#,
        "dns" => r#"<path d="M20 13H4c-.55 0-1 .45-1 1v6c0 .55.45 1 1 1h16c.55 0 1-.45 1-1v-6c0-.55-.45-1-1-1zM7 19c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zM20 3H4c-.55 0-1 .45-1 1v6c0 .55.45 1 1 1h16c.55 0 1-.45 1-1V4c0-.55-.45-1-1-1zM7 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2z"/>"#,
        "key" => r#"<path d="M12.65 10A5.99 5.99 0 0 0 7 6c-3.31 0-6 2.69-6 6s2.69 6 6 6a5.99 5.99 0 0 0 5.65-4H17v4h4v-4h2v-4H12.65zM7 14c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2z"/>"#,
        "rocket" => r#"<path d="M12 2.5c3.5 2.1 5.5 5.9 5.5 9.8 0 1.6-.3 3.1-.9 4.5l-1.8-1.1c.4-1.1.7-2.2.7-3.4 0-2.9-1.3-5.7-3.5-7.5C9.8 6.6 8.5 9.4 8.5 12.3c0 1.2.2 2.3.7 3.4l-1.8 1.1c-.6-1.4-.9-2.9-.9-4.5 0-3.9 2-7.7 5.5-9.8zM12 10a2 2 0 1 0 0 4 2 2 0 0 0 0-4zm-3.4 9.1 1.6-1v2.6c0 .5-.6.8-1 .5l-1.3-1c-.3-.3-.3-.8 0-1.1l.7-.7v.7zm6.8 0 .7.7c.3.3.3.8 0 1.1l-1.3 1c-.4.3-1 0-1-.5v-2.6l1.6 1v-.7z"/>"#,
        "clock" => r#"<path d="M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8zm.5-13H11v6l5.25 3.15.75-1.23-4.5-2.67z"/>"#,
        "replay" => r#"<path d="M12 5V1L7 6l5 5V7c3.31 0 6 2.69 6 6s-2.69 6-6 6-6-2.69-6-6H4c0 4.42 3.58 8 8 8s8-3.58 8-8-3.58-8-8-8z"/>"#,
        "menu" => r#"<path d="M3 18h18v-2H3v2zm0-5h18v-2H3v2zm0-7v2h18V6H3z"/>"#,
        _ => "",
    }
}

/// An inline icon, sized by the `i` class the stylesheet owns.
pub fn svg(name: &str) -> String {
    format!(
        r#"<svg class="i" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">{}</svg>"#,
        icon(name)
    )
}

/// The one place the admin borrows another set: the appearance menu uses
/// lucide's stroked sun, moon and monitor, because no filled Material glyph
/// reads as cleanly for it. Same `class="i"` contract as [`svg`].
pub fn svg_stroke(name: &str) -> String {
    let body = match name {
        "sun" => r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/>"#,
        "moon" => r#"<path d="M20.985 12.486a9 9 0 1 1-9.473-9.472c.405-.022.617.46.402.803a6 6 0 0 0 8.268 8.268c.344-.215.825-.004.803.401"/>"#,
        "monitor" => r#"<rect width="20" height="14" x="2" y="3" rx="2"/><line x1="8" x2="16" y1="21" y2="21"/><line x1="12" x2="12" y1="17" y2="21"/>"#,
        _ => "",
    };
    format!(
        r#"<svg class="i t-{name}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{body}</svg>"#
    )
}

// ---------------------------------------------------------------------------
// Appearance
// ---------------------------------------------------------------------------

/// Which colour scheme a visitor has asked for.
///
/// Vuuut calls this "night shift" and keeps it per user; there is no user here
/// on the public pages, so it rides in a cookie and is resolved server-side.
/// `System` is the one choice the server cannot settle, and it is the only one
/// that needs the media query in the stylesheet.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
    System,
}

/// The cookie the appearance choice lives in. Not `Secure`-only: the platform
/// runs over plain HTTP in development, and a colour scheme is not a secret.
pub const THEME_COOKIE: &str = "pro_theme";

impl Theme {
    pub fn parse(raw: &str) -> Option<Theme> {
        match raw.trim() {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            "system" => Some(Theme::System),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::System => "system",
        }
    }

    /// The class that goes on `<html>`. `light` needs none — it is the
    /// stylesheet's own `:root`.
    pub(crate) fn html_class(self) -> &'static str {
        match self {
            Theme::Light => "",
            Theme::Dark => " class=\"dark\"",
            Theme::System => " class=\"system\"",
        }
    }
}

// ---------------------------------------------------------------------------
// The stylesheet
// ---------------------------------------------------------------------------

/// The dark scheme's tokens, as a declaration list.
///
/// Held apart from the rest because it is emitted twice: once for the class a
/// `dark` choice puts on `<html>`, and once inside a `prefers-color-scheme`
/// query for the `system` choice the server cannot resolve itself.
const DARK: &str = r#"
  color-scheme: dark;
  --primary: #FFB1C8; --on-primary: #5E1133;
  --primary-container: #7B294B; --on-primary-container: #FFD9E0;
  --secondary-container: #5B4149; --on-secondary-container: #FFD9DE;
  --tertiary-container: #6B5300; --on-tertiary-container: #FFE396;
  --error: #FFB4AB; --error-container: #93000A; --on-error-container: #FFDAD6;
  --surface: #171214; --on-surface: #ECE0E3; --on-surface-variant: #D0C2C6;
  --sc-lowest: #120E10; --sc-low: #1F1A1C; --sc: #241F21; --sc-high: #2F292B; --sc-highest: #3A3436;
  --outline: #998D91; --outline-variant: #4B3F42;
  --input-outline: var(--outline);
  --field-focus-border: color-mix(in srgb, var(--primary) 65%, transparent);
  --field-focus-halo: color-mix(in srgb, var(--primary) 11%, transparent);
  --inverse-surface: #ECE0E3; --inverse-on-surface: #352F30;
  --blue-bg: #1F3E75; --blue-fg: #AECBFF;
  --green-bg: #173B23; --green-fg: #9CD8AA;
  --amber-bg: #54420A; --amber-fg: #F1CE7F;
  --purple-bg: #4A3085; --purple-fg: #D0BCFF;
  --pink-bg: #672739; --pink-fg: #FFB1C8;
  --teal-bg: #0C4A58; --teal-fg: #8FD8EA;
  --red-bg: #6A1B16; --red-fg: #FFB4AB;
  --slate-bg: #2C2F36; --slate-fg: #C6CAD8;
  --shadow-1: 0 1px 2px rgba(0,0,0,.5); --shadow-2: 0 2px 8px rgba(0,0,0,.55);
  --glass: rgba(46,37,48,.72);
  --glass-strong: rgba(34,26,36,.91);
  --glass-film: rgba(255,255,255,.08);
  --glass-stroke: rgba(255,235,247,.14);
  --glass-edge: rgba(255,242,249,.15);
  --glass-hover: rgba(255,212,233,.11);
  --glass-press: rgba(255,212,233,.18);
  --glass-shadow: 0 14px 34px -20px rgba(0,0,0,.8);
  --field-surface: #2b232e;
  --ambient-rose: #4a263a;
  --ambient-lilac: #352946;
  --ambient-blue: #22354b;
  --viz-1: #338ced; --viz-2: #e76624; --viz-3: #00a888; --viz-4: #d28e05; --viz-5: #e24d8b; --viz-6: #0aac23;
  --grid: rgba(255,235,247,.1);
"#;

/// Everything but the dark tokens.
const BASE: &str = r#"
/* ---------------------------------------------------------------------------
   Material 3 — a tonal palette generated from Ghost's brand pink (#FF1A75),
   light and dark schemes, and M3 component styles. The same system the Vuuut
   CMS port's admin uses, so the two surfaces read as one product.
--------------------------------------------------------------------------- */
:root {
  color-scheme: light;
  --primary: #984059; --on-primary: #fff;
  --primary-container: #FFD9E0; --on-primary-container: #3E071D;
  --secondary-container: #FADDE1; --on-secondary-container: #2B151A;
  --tertiary-container: #FBDEA7; --on-tertiary-container: #291800;
  --error: #BA1A1A; --error-container: #FFDAD6; --on-error-container: #410002;
  --surface: #FFF8F8; --on-surface: #201A1B; --on-surface-variant: #514347;
  --sc-lowest: #FFFFFF; --sc-low: #FAEFF1; --sc: #F4EAEC; --sc-high: #EFDFE3; --sc-highest: #E9DBDF;
  --outline: #847375; --outline-variant: #D7C3C7;
  --input-outline: color-mix(in srgb, var(--outline-variant) 58%, transparent);
  --field-focus-border: color-mix(in srgb, var(--primary) 72%, transparent);
  --field-focus-halo: color-mix(in srgb, var(--primary) 14%, transparent);
  --inverse-surface: #352F30; --inverse-on-surface: #F9EDEF;
  --blue-bg: #D8E2FF; --blue-fg: #001A41;
  --green-bg: #C4EED0; --green-fg: #0C3D24;
  --amber-bg: #FFDF9E; --amber-fg: #483000;
  --purple-bg: #EADDFF; --purple-fg: #21005D;
  --pink-bg: #FFD9E0; --pink-fg: #3E071D;
  --teal-bg: #BEE9F2; --teal-fg: #0A495B;
  --red-bg: #FFDAD6; --red-fg: #410002;
  --slate-bg: #E0E2EC; --slate-fg: #1B1C22;
  --font: 'Outfit', 'Google Sans', 'Product Sans', system-ui, -apple-system, sans-serif;
  /* Editorial serif for headlines. Fraunces is a variable face with an
     optical-size axis, so a 15px card title and a 30px hero title are drawn
     with different contrast rather than the same outline scaled. */
  --display: 'Fraunces', 'Iowan Old Style', Georgia, 'Times New Roman', serif;
  --mono: 'Roboto Mono', ui-monospace, 'SF Mono', Menlo, monospace;
  --ease: cubic-bezier(.2,0,0,1);
  --dur: .18s;
  --shadow-1: 0 1px 2px rgba(0,0,0,.08), 0 1px 3px 1px rgba(0,0,0,.04);
  --shadow-2: 0 1px 2px rgba(0,0,0,.1), 0 2px 6px 2px rgba(0,0,0,.05);
  --glass: rgba(255,255,255,.66);
  --glass-strong: rgba(255,250,253,.91);
  --glass-film: rgba(255,255,255,.44);
  --glass-stroke: rgba(125,77,106,.19);
  --glass-edge: rgba(255,255,255,.91);
  --glass-hover: color-mix(in srgb, var(--primary) 9%, transparent);
  --glass-press: color-mix(in srgb, var(--primary) 15%, transparent);
  --glass-shadow: 0 14px 32px -23px rgba(66,27,53,.46);
  --glass-blur: saturate(155%) blur(18px);
  --field-surface: #fff9fc;
  --ambient-rose: #f8d1e3;
  --ambient-lilac: #e8dbf6;
  --ambient-blue: #dbeafa;
  --viz-1: #257de0; --viz-2: #f47230; --viz-3: #00b894; --viz-4: #f2a600; --viz-5: #ee7fac; --viz-6: #008a17;
  --grid: rgba(60,30,45,.1);
}
*, *::before, *::after { box-sizing: border-box; }
html { scrollbar-color: var(--outline-variant) transparent; }
body { font-family: var(--font); margin: 0; background: var(--surface); color: var(--on-surface);
  font-size: 15px; line-height: 1.5; -webkit-font-smoothing: antialiased; }
::selection { background: var(--primary-container); color: var(--on-primary-container); }
a { color: inherit; }
svg.i { width: 22px; height: 22px; flex: none; display: block; }
code, .mono { font-family: var(--mono); }
.muted { color: var(--on-surface-variant); }
.small { font-size: 13px; }
.hint, .help { color: var(--on-surface-variant); font-size: 13px; margin: 6px 0 0; }
.sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px;
  overflow: hidden; clip: rect(0 0 0 0); white-space: nowrap; border: 0; }
[hidden] { display: none !important; }
.frozen { display: contents; border: 0; }
.frozen .btn, .frozen .switch, .frozen .field { opacity: .45; pointer-events: none; }
.frozen details.confirm > summary { pointer-events: none; }

/* ---- shell: nav rail + content ----
   The rail is a 246px column with the same proportions as the Click
   dashboard's sidebar: generous top padding, the brand given real room
   beneath it, pill-shaped tabs. It is sticky and never scrolls itself — the
   nav list inside it does — so a popover in its foot can reach past its
   edge instead of growing the rail a scrollbar. */
.shell { display: flex; min-height: 100vh; --rail-w: 246px; isolation: isolate; }
.shell::before { content: ""; position: fixed; inset: 0; z-index: -1; pointer-events: none;
  background:
    radial-gradient(ellipse 70% 61% at 12% 0%, var(--ambient-rose), transparent 74%),
    radial-gradient(ellipse 75% 68% at 96% 9%, var(--ambient-lilac), transparent 79%),
    radial-gradient(ellipse 82% 66% at 78% 106%, var(--ambient-blue), transparent 80%),
    var(--surface); }
.rail { width: var(--rail-w); flex: none; padding: 20px 13px 12px; display: flex; flex-direction: column;
  --rail-top: #50233e; --rail-mid: #35213e; --rail-bottom: #202743;
  position: sticky; top: 0; height: 100vh; height: 100dvh; z-index: 30;
  color: var(--on-surface);
  background: linear-gradient(157deg, var(--rail-top), var(--rail-mid) 54%, var(--rail-bottom));
  border-right: 1px solid var(--glass-stroke); }
html.dark .rail { --rail-top: #32172a; --rail-mid: #24172d; --rail-bottom: #151c31; }
@media (prefers-color-scheme: dark) {
  html.system .rail { --rail-top: #32172a; --rail-mid: #24172d; --rail-bottom: #151c31; }
}
.rail .nav-scroll { flex: 1 1 auto; min-height: 0; overflow-y: auto; overflow-x: hidden;
  scrollbar-width: thin; scrollbar-color: var(--outline-variant) transparent;
  margin: 0 -6px; padding: 0 6px; }
/* The brand lockup: mark beside wordmark, with the tag letterspaced under
   it. The 40px beneath is what separates it from the first tab, so the
   column reads as masthead, then navigation, rather than one list. */
.brand { display: flex; align-items: center; gap: 12px; min-height: 0;
  padding: 10px 12px; margin: 0 0 40px; color: inherit; text-decoration: none; border-radius: 16px; }
.brand:hover { background: var(--glass-hover); }
.rail .brand-mark, .auth-logo { box-shadow: inset 0 1px 0 var(--glass-edge), 0 7px 14px -9px rgba(32,4,23,.72); }
.brand:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
/* The platform's tile: an italic serif `v` on a rounded square with one
   corner squared off, the arrow riding its top-right — the Click
   dashboard's mark, drawn at this rail's scale. */
.brand-mark { font-family: Georgia, 'Iowan Old Style', serif; font-style: italic; font-weight: 400;
  width: 40px; height: 43px; border-radius: 14px 14px 14px 4px; display: grid; place-items: center;
  background: var(--primary); color: var(--on-primary); font-size: 37px; line-height: 1;
  position: relative; flex: none; }
.brand-mark span { position: absolute; font-family: var(--font); font-style: normal; font-weight: 600;
  font-size: 16px; line-height: 1; right: 3px; top: 2px; }
.brand .brand-name { min-width: 0; overflow-wrap: anywhere; }
/* The wordmark and its sub-label at the Click dashboard's scale: a tight,
   heavy name with a tiny tracked-out caption in the accent beneath it. */
.brand b { font-size: 26px; font-weight: 650; letter-spacing: -1.2px; display: block; line-height: 1; }
.brand .tag { display: block; font-size: 9px; font-weight: 700; text-transform: uppercase;
  letter-spacing: 4px; color: var(--primary); margin: 5px 0 0 2px; line-height: 1.5;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
/* With a search field under it the masthead needs less air. */
.brand:has(+ .rail-search) { margin-bottom: 18px; }
.rail-search { position: relative; display: flex; align-items: center; margin: 0 2px 22px; flex: none; }
.rail-search button { position: absolute; left: 5px; width: 34px; height: 34px; display: grid; place-items: center; padding: 0;
  background: none; border: 0; border-radius: 999px; color: var(--on-surface-variant); cursor: pointer; }
.rail-search button svg { width: 18px; height: 18px; }
.rail-search button:hover { color: var(--on-surface); }
.rail-search input { width: 100%; height: 44px; padding: 0 14px 0 42px; font: inherit; font-size: 13.5px; color: var(--on-surface);
  background: var(--glass-hover); border: 1px solid var(--glass-stroke); border-radius: 999px; }
.rail-search input::placeholder { color: var(--on-surface-variant); opacity: 1; }
.rail-search input:focus { outline: 2px solid var(--primary); outline-offset: 1px; }
.rail-search button:focus-visible { outline: 2px solid var(--primary); outline-offset: 1px; }
/* Tabs: 44px pills, which is the Click sidebar's row, and a 4px rhythm
   between them so the selected one reads as a shape, not a stripe. */
.nav-item { display: flex; align-items: center; gap: 14px; padding: 9px 14px; margin: 4px 0; border-radius: 999px;
  text-decoration: none; color: var(--on-surface-variant); font-size: 13.5px; font-weight: 500;
  transition: background var(--dur) var(--ease), color var(--dur) var(--ease), box-shadow var(--dur) var(--ease); position: relative; }
.nav-item:hover { background: var(--glass-hover); color: var(--on-surface); }
.nav-item.active { background: linear-gradient(180deg, rgba(255,240,250,.24), rgba(255,228,247,.12));
  color: var(--on-surface); font-weight: 600;
  box-shadow: inset 0 1px 0 var(--glass-edge), inset 0 0 0 1px var(--glass-stroke),
    0 6px 15px -11px rgba(0,0,0,.84); }
.nav-item:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.nav-item .nav-label { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
/* The rail runs at its own, tighter scale: the tinted squares elsewhere lead
   56px list rows, where 40px is right; as navigation they only have to read
   at a glance. 26px inside a 9px-padded pill makes the 44px row. */
.rail .ic { width: 26px; height: 26px; border-radius: 9px; box-shadow: inset 0 1px 0 rgba(255,255,255,.18); }
.rail .ic svg { width: 16px; height: 16px; }
.ic { width: 40px; height: 40px; border-radius: 14px; display: grid; place-items: center; flex: none; }
.ic svg { width: 21px; height: 21px; }
.tint-blue { background: var(--blue-bg); color: var(--blue-fg); }
.tint-green { background: var(--green-bg); color: var(--green-fg); }
.tint-amber { background: var(--amber-bg); color: var(--amber-fg); }
.tint-purple { background: var(--purple-bg); color: var(--purple-fg); }
.tint-pink { background: var(--pink-bg); color: var(--pink-fg); }
.tint-teal { background: var(--teal-bg); color: var(--teal-fg); }
.tint-red { background: var(--red-bg); color: var(--red-fg); }
.tint-slate { background: var(--slate-bg); color: var(--slate-fg); }
.rail-foot { margin-top: auto; padding: 6px; position: relative; border-radius: 19px;
  border: 1px solid var(--glass-stroke); background: var(--glass-film); box-shadow: inset 0 1px 0 var(--glass-edge); }
.who { display: flex; align-items: center; gap: 7px; padding: 3px; }
.avatar { width: 30px; height: 30px; border-radius: 50%; background: var(--primary); color: var(--on-primary);
  display: grid; place-items: center; font-weight: 600; font-size: 13px; flex: none; }
.who b { font-size: 13px; font-weight: 600; display: block; line-height: 1.2; }
/* The name and the address, not the avatar — which is a span too, and sits
   in the same block. Catching it here left the initial 11px and painted in
   the muted text colour, which on the primary disc is all but invisible. */
.who span:not(.avatar) { font-size: 11px; color: var(--on-surface-variant); }
.rail .icon-btn { width: 32px; height: 32px; }
.rail .icon-btn svg.i { width: 18px; height: 18px; }
/* The account block is a link to your own profile; long names and addresses
   must not push out the rail. */
.who-link { display: flex; align-items: center; gap: 10px; flex: 1; min-width: 0;
  color: inherit; text-decoration: none; border-radius: 999px; padding: 4px; margin: -4px;
  transition: background var(--dur) var(--ease); }
.who-link:hover, .who-link[aria-current] { background: var(--glass-hover); }
.who-link:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.who-link > div { min-width: 0; }
/* Clipping applies to the two lines of text. The avatar is excluded because
   it is not text: `display: block` would override the grid that centres the
   initial in its disc, and drop the letter into the top-left corner. */
.who-link b, .who-link span:not(.avatar) { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; display: block; }
/* Content runs to 1500px — the Click dashboard's measure — with a gutter
   that grows with the viewport, so a 27" display gets a wide, evenly
   framed page rather than an 1120px column marooned in blank surface. */
.main { flex: 1; min-width: 0; }
.content { max-width: 1500px; margin: 0 auto; padding: 0 clamp(24px, 3vw, 48px) 64px; }
.content.narrow { max-width: 640px; }
.shell .content { padding-top: 16px; }

/* ---- appearance menu ----
   Vuuut's own switcher offers Dark, Light and System from the account menu.
   Same trio here — in the rail foot beside sign-out on the panels, in the top
   bar on the public pages, and in the corner of the chrome-free auth and error
   pages — and with no script, so each row is a one-button form that posts the
   choice and comes back. */
.theme-menu > summary { list-style: none; }
.theme-menu > summary::-webkit-details-marker { display: none; }
/* The button shows the *resolved* scheme, not the preference: System on a
   dark OS is a moon, and only the class on <html> flips the glyph. */
.theme-menu > summary .t-moon { display: none; }
html.dark .theme-menu > summary .t-moon { display: block; }
html.dark .theme-menu > summary .t-sun { display: none; }
/* The popover anchors to the switcher itself, so it opens beside the button
   wherever the button is put. That default matters: an absolutely positioned
   box with no positioned ancestor falls back to the initial containing block,
   and `bottom: 100%` against *that* lands the menu off the top of the page —
   which is what made the public pages' switcher unclickable. Opening downward
   is likewise the safe default, because every placement but the rail's sits at
   the top of the viewport. The rail is the one exception, right below. */
.theme-menu { position: relative; }
.theme-menu .pop { position: absolute; top: calc(100% + 10px); bottom: auto; left: auto; right: 0;
  width: 220px; z-index: 45;
  background: var(--glass-strong); border: 1px solid var(--glass-stroke); border-radius: 18px;
  backdrop-filter: var(--glass-blur); -webkit-backdrop-filter: var(--glass-blur);
  box-shadow: var(--shadow-2), inset 0 1px 0 var(--glass-edge); padding: 6px; }
/* In the rail the popover anchors to the whole rail-foot row rather than the
   32px button, so it can span the rail's width and still open inside it — the
   rail scrolls, and a box hanging past its edge would grow a scrollbar. The
   foot sits at the bottom of a tall column, so there it opens upward. */
.rail .theme-menu { position: static; }
.rail .theme-menu .pop { top: auto; bottom: calc(100% + 10px); left: 0; right: 0; width: auto; }
.pop-title { margin: 6px 12px 8px; font-size: 11px; font-weight: 600; letter-spacing: .06em;
  text-transform: uppercase; color: var(--on-surface-variant); }
.menu-item { display: flex; align-items: center; gap: 10px; padding: 9px 12px; border-radius: 9px;
  font-size: 13.5px; font-weight: 500; color: var(--on-surface); text-decoration: none;
  width: 100%; border: none; background: none; font-family: inherit; text-align: left; cursor: pointer; }
.menu-item:hover { background: var(--glass-hover); }
.menu-item:focus-visible { outline: 2px solid var(--primary); outline-offset: -2px; }
.menu-item .ck { width: 18px; height: 18px; flex: none; display: grid; place-items: center;
  color: transparent; margin-left: auto; }
.menu-item .ck svg { width: 16px; height: 16px; }
.menu-item.on { font-weight: 600; }
.menu-item.on .ck { color: var(--primary); }
/* The leading glyph only — the check rides in .ck, whose transparent colour
   is what hides it on the rows that are not chosen. */
.theme-menu .menu-item > svg.i { width: 17px; height: 17px; color: var(--on-surface-variant); }
.theme-menu .menu-item.on > svg.i { color: inherit; }
.theme-menu form { display: contents; }

/* ---- page head (sticky top app bar per page) ---- */
.page-head { position: sticky; top: 0; z-index: 20; display: flex; align-items: center; gap: 16px;
  padding: 22px 4px 16px; margin-bottom: 8px;
  background: color-mix(in srgb, var(--surface) 82%, transparent); backdrop-filter: blur(16px);
  -webkit-backdrop-filter: blur(16px); }
.shell .page-head { top: 12px; padding: 14px 20px; margin: 0 0 18px; border-radius: 23px;
  background: var(--glass-strong); border: 1px solid var(--glass-stroke);
  backdrop-filter: var(--glass-blur); -webkit-backdrop-filter: var(--glass-blur);
  box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.page-head h1 { margin: 0; font-size: 25px; font-weight: 600; letter-spacing: -.016em; line-height: 1.2; }
.page-head .sub { margin: 2px 0 0; font-size: 13.5px; color: var(--on-surface-variant); }
.page-head .sub a { text-decoration: none; border-bottom: 1px solid var(--outline-variant); }
.page-head .heading { min-width: 0; }
.page-head .actions { margin-left: auto; display: flex; gap: 10px; align-items: center;
  flex-wrap: wrap; justify-content: flex-end; }
/* List-shaped pages borrow the editorial face, so the page has one voice. */
.page-head.editorial h1 { font-family: var(--display); font-optical-sizing: auto;
  font-weight: 600; letter-spacing: -.025em; font-size: clamp(25px, 2.4vw, 32px); }

/* ---- groups, cards, rows ---- */
.section { font-size: 12px; font-weight: 700; color: var(--on-surface-variant);
  padding: 23px 9px 10px; letter-spacing: .075em; text-transform: uppercase; }
.card { background: var(--sc-lowest); border-radius: 24px; margin-bottom: 14px; overflow: hidden;
  box-shadow: var(--shadow-1); }
.shell .card, .auth-box .card { background: var(--glass); border: 1px solid var(--glass-stroke);
  border-radius: 26px; box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge);
  backdrop-filter: var(--glass-blur); -webkit-backdrop-filter: var(--glass-blur); }
.card.padded { padding: 20px; }
.card.flush { padding: 0; }
.rows .row { display: flex; align-items: center; gap: 16px; padding: 13px 20px; position: relative;
  text-decoration: none; color: inherit; transition: background var(--dur) var(--ease); }
.rows .row + .row::before { content: ""; position: absolute; top: 0; left: 76px; right: 0; height: 1px;
  background: var(--outline-variant); }
a.row:hover, .rows .row.hoverable:hover { background: var(--glass-hover); }
.rows a.row:active, .rows .row.hoverable:active { background: var(--glass-press); }
.rows .row .body { flex: 1; min-width: 0; }
/* Title over detail, each clipped to the body's width. Plain inline spans
   would let a long value run through the chips and buttons to the right:
   ellipsis only applies to a block-level box with a width to overflow. */
.rows .row .title { display: block; font-size: 15.5px; font-weight: 500;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.rows .row .detail { display: block; font-size: 13px; color: var(--on-surface-variant);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.rows .row .detail code { font-family: var(--mono); font-size: 12px; }
.rows.settings .row .title, .rows.settings .row .detail { white-space: normal; overflow: visible; text-overflow: clip; }
.trailing { margin-left: auto; display: flex; align-items: center; gap: 8px; flex: none; flex-wrap: wrap;
  justify-content: flex-end; }
.chev { color: var(--on-surface-variant); opacity: .7; }
.divider { height: 1px; background: var(--outline-variant); margin: 0; border: 0; }

/* ---- chips ---- */
.chip { display: inline-flex; align-items: center; gap: 6px; height: 26px; padding: 0 12px;
  border-radius: 8px; font-size: 12px; font-weight: 600; letter-spacing: .2px; white-space: nowrap;
  background: var(--sc-high); color: var(--on-surface-variant); }
.chip.ok { background: var(--green-bg); color: var(--green-fg); }
.chip.warn { background: var(--amber-bg); color: var(--amber-fg); }
.chip.bad { background: var(--red-bg); color: var(--red-fg); }
.chip.idle { background: var(--slate-bg); color: var(--slate-fg); }
.chip.info { background: var(--blue-bg); color: var(--blue-fg); }
.chip.tonal { background: var(--secondary-container); color: var(--on-secondary-container); }
.chip.outline { background: transparent; border: 1px solid var(--outline); }

/* ---- segmented filter tabs (a row of links) ---- */
.seg-bar { display: flex; flex-wrap: wrap; gap: 8px; margin: 2px 0 16px; }
.seg { display: inline-flex; align-items: center; gap: 8px; height: 36px; padding: 0 16px;
  border-radius: 999px; font-size: 13.5px; font-weight: 500; text-decoration: none;
  color: var(--on-surface-variant); background: transparent;
  border: 1px solid var(--outline-variant); transition: all var(--dur) var(--ease); }
.seg:hover { background: color-mix(in srgb, var(--on-surface) 5%, transparent); color: var(--on-surface); }
.seg.on { background: var(--secondary-container); color: var(--on-secondary-container);
  border-color: transparent; font-weight: 600; }
.seg:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.seg-count { display: inline-grid; place-items: center; min-width: 22px; height: 22px; padding: 0 6px;
  border-radius: 999px; font-size: 11.5px; font-weight: 600; font-variant-numeric: tabular-nums;
  background: color-mix(in srgb, var(--on-surface) 8%, transparent); color: inherit; }
.seg.on .seg-count { background: color-mix(in srgb, var(--on-secondary-container) 14%, transparent); }

/* ---- buttons ---- */
.btn { display: inline-flex; align-items: center; justify-content: center; gap: 8px; height: 42px;
  padding: 0 24px; border-radius: 999px; border: none; background: var(--primary); color: var(--on-primary);
  font-family: inherit; font-size: 14px; font-weight: 600; letter-spacing: .1px; text-decoration: none;
  cursor: pointer; white-space: nowrap;
  transition: box-shadow var(--dur) var(--ease), transform .1s var(--ease), background var(--dur) var(--ease); }
.btn:hover { box-shadow: var(--shadow-1); }
.shell .btn:not(.text):not(.outlined), .auth .btn:not(.text):not(.outlined) {
  background-image: linear-gradient(180deg, rgba(255,255,255,.12), transparent 78%);
  box-shadow: inset 0 1px 0 rgba(255,255,255,.26); }
.shell .btn:not(.text):not(.outlined):hover { box-shadow: var(--shadow-2), inset 0 1px 0 rgba(255,255,255,.26); }
.shell .btn[disabled]:hover { box-shadow: none; }
.btn:active { transform: scale(.97); }
.btn svg.i { width: 18px; height: 18px; }
.btn.tonal { background: var(--secondary-container); color: var(--on-secondary-container); }
.btn.outlined { background: transparent; border: 1px solid var(--outline); color: var(--primary); }
.btn.outlined:hover { background: color-mix(in srgb, var(--primary) 8%, transparent); }
.btn.text { background: transparent; color: var(--primary); padding: 0 14px; }
.btn.text:hover { background: color-mix(in srgb, var(--primary) 10%, transparent); box-shadow: none; }
.btn.danger { background: var(--error); color: var(--sc-lowest); }
html.dark .btn.danger:not(.outlined, .text) { color: var(--inverse-on-surface); }
.btn.outlined.danger, .btn.text.danger { background: transparent; color: var(--error); border-color: var(--error); }
.btn.outlined.danger:hover, .btn.text.danger:hover { background: color-mix(in srgb, var(--error) 10%, transparent); }
.btn.small { height: 34px; padding: 0 16px; font-size: 13px; }
.btn.block { width: 100%; }
.btn[disabled] { opacity: .45; cursor: not-allowed; box-shadow: none; }
.btn:focus-visible, .icon-btn:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.icon-btn { width: 40px; height: 40px; border-radius: 50%; border: none; background: transparent;
  color: var(--on-surface-variant); display: inline-grid; place-items: center; cursor: pointer; flex: none;
  transition: background var(--dur) var(--ease), color var(--dur) var(--ease); text-decoration: none; }
.icon-btn:hover { background: color-mix(in srgb, var(--on-surface) 8%, transparent); color: var(--on-surface); }
.icon-btn.danger:hover { background: var(--error-container); color: var(--on-error-container); }
.icon-btn svg.i { width: 20px; height: 20px; }
form.inline { display: inline-flex; margin: 0; }

/* ---- confirmation, without script ----
   Every page is served under `default-src 'none'`, which blocks an inline
   submit handler as surely as it blocks a script element — so a `confirm()`
   prompt would simply never appear. A <details> holding the real submit
   button gives the same two-step with no script at all: the first click
   opens the question, and only the button inside it posts. */
.confirm { position: relative; display: inline-flex; }
.confirm > summary { list-style: none; }
.confirm > summary::-webkit-details-marker { display: none; }
.confirm > summary:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.confirm .pop { position: absolute; right: 0; top: calc(100% + 8px); z-index: 50;
  width: min(320px, calc(100vw - 32px)); padding: 16px; text-align: left;
  background: var(--sc-lowest); border: 1px solid var(--outline-variant); border-radius: 18px;
  box-shadow: var(--shadow-2); }
.confirm .pop p { margin: 0 0 14px; font-size: 13.5px; color: var(--on-surface-variant); line-height: 1.5; }
.confirm .pop .pop-title { margin: 0 0 6px; font-size: 14.5px; font-weight: 600;
  color: var(--on-surface); text-transform: none; letter-spacing: 0; padding: 0; }
.confirm .pop .btn { width: 100%; }
/* A card clips itself to its rounded corners, which clips the popover away
   entirely when the confirmation sits in the card's last row — the Delete
   row of a site's Maintenance card, where it matters most. Lift the clip
   only while a confirmation is open, so the corners stay crisp otherwise. */
.card:has(.confirm[open]) { overflow: visible; }
.shell .card:has(.confirm[open]) { position: relative; z-index: 10; }

/* ---- text fields (M3 outlined, floating label) ---- */
.field { position: relative; display: block; margin-bottom: 16px; }
.field input, .field textarea, .field select { width: 100%; font-family: inherit; font-size: 15px;
  color: var(--on-surface); background: transparent;
  border: 1px solid color-mix(in srgb, var(--outline-variant) 58%, transparent);
  border-radius: 12px; padding: 22px 14px 6px; outline: none; caret-color: var(--primary);
  transition: border-color var(--dur) var(--ease), box-shadow var(--dur) var(--ease); }
.field textarea { resize: vertical; min-height: 96px; }
.field > span:not(.car) { position: absolute; left: 11px; top: 15px; font-size: 15px; color: var(--on-surface-variant);
  padding: 0 5px; pointer-events: none; transition: all var(--dur) var(--ease); background: var(--sc-lowest); }
.field input:focus, .field textarea:focus, .field select:focus { border-color: var(--field-focus-border);
  box-shadow: 0 0 0 3px var(--field-focus-halo); }
.field input[disabled], .field select[disabled] { color: var(--on-surface-variant);
  background: color-mix(in srgb, var(--on-surface) 4%, transparent); cursor: not-allowed; }
/* Asked of the field, not of the input's next sibling. `input + span` is the
   obvious way to write a floating label and it breaks in the wild: password
   managers inject their own button directly after the input they offer to
   fill, which leaves the label sitting on top of the value. `:has()` does not
   care where in the field the control is. */
.field:focus-within > span:not(.car),
.field:has(input:not(:placeholder-shown)) > span:not(.car),
.field:has(textarea:not(:placeholder-shown)) > span:not(.car),
.field:has(input[placeholder]:not([placeholder=" "]):not([placeholder=""])) > span:not(.car),
.field:has(select) > span:not(.car),
.field.fixed > span:not(.car), .field:has(textarea) > span:not(.car) { top: -8px; font-size: 12px; font-weight: 600;
  color: var(--primary); background: var(--sc-lowest); border-radius: 4px; }
.field:has(input[disabled]) > span:not(.car), .field:has(select[disabled]) > span:not(.car) { color: var(--on-surface-variant); }
.field select { appearance: none; -webkit-appearance: none; cursor: pointer; padding-right: 40px; }
.field .car { position: absolute; right: 12px; top: 50%; transform: translateY(-50%); pointer-events: none;
  color: var(--on-surface-variant); width: 20px; height: 20px; }
.field .car svg { width: 20px; height: 20px; }
/* A field on a card that is itself tinted needs its label's backing to match,
   or the notch in the outline reads as a white sticker. */
.card.padded .field > span:not(.car) { background: var(--sc-lowest); }
.shell .card .field > span:not(.car), .auth .card .field > span:not(.car) { background: transparent; }
.shell .card .field:is(:focus-within, .fixed, :has(input:not(:placeholder-shown)), :has(textarea), :has(select)) > span:not(.car),
.auth .card .field:is(:focus-within, .fixed, :has(input:not(:placeholder-shown)), :has(textarea), :has(select)) > span:not(.car) {
  background: var(--field-surface); }
.grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 14px; }
/* A field and the button that submits it, on one line. The fields carry
   bottom margin for stacked forms, and in a flex row that margin is part of
   the item: `align-items: flex-end` would then line the button up with the
   margin's edge, leaving it 16px below the input it belongs to. */
.inline-form { display: flex; gap: 12px; align-items: flex-end; flex-wrap: wrap; }
.inline-form .field { margin-bottom: 0; flex: 1; min-width: 220px; }
.badge { display: inline-flex; align-items: center; gap: 4px; margin-left: 8px; font-size: 10.5px;
  font-weight: 700; text-transform: uppercase; letter-spacing: .07em; padding: 2px 7px;
  border-radius: 6px; vertical-align: middle; }
.badge.locked { background: var(--amber-bg); color: var(--amber-fg); }
.badge.set { background: var(--blue-bg); color: var(--blue-fg); }

/* ---- switch (M3) ---- */
.switch { position: relative; display: inline-flex; flex: none; cursor: pointer; }
.switch input { position: absolute; opacity: 0; width: 100%; height: 100%; margin: 0; cursor: pointer; }
.switch .track { width: 52px; height: 32px; border-radius: 16px; background: var(--sc-highest);
  box-shadow: inset 0 0 0 2px var(--input-outline); transition: all .2s var(--ease); display: flex; align-items: center; }
.switch .thumb { width: 16px; height: 16px; border-radius: 50%; background: var(--input-outline);
  margin-left: 6px; transition: all .2s var(--ease); }
.switch input:checked ~ .track { background: var(--primary); box-shadow: none; }
.switch input:checked ~ .track .thumb { width: 24px; height: 24px; background: var(--on-primary);
  margin-left: auto; margin-right: 6px; }
.switch input:focus-visible ~ .track { outline: 2px solid var(--primary); outline-offset: 3px; }
.switch input:disabled ~ .track { opacity: .5; cursor: not-allowed; }
.toggle-row { display: flex; align-items: center; gap: 14px; min-height: 48px; }
.toggle-row .label { flex: 1; min-width: 0; }
.toggle-row .label b { display: block; font-size: 14.5px; font-weight: 500; }
.toggle-row .label span { display: block; font-size: 12.5px; line-height: 1.4; color: var(--on-surface-variant); }

/* ---- compact trailing controls for settings rows ----
   A row already states what the setting is, on the left. The control beside
   it is the value alone: one line, vertically centred, no floating label and
   none of the head room a label would need. */
.selbox, .textbox { position: relative; display: inline-flex; flex: none; }
.selbox select, .textbox input { height: 40px; min-width: 160px; max-width: 260px;
  border: 1px solid var(--input-outline); border-radius: 12px; background: transparent; color: var(--on-surface);
  font-family: inherit; font-size: 13.5px; font-weight: 500; outline: none;
  transition: border-color var(--dur) var(--ease), box-shadow var(--dur) var(--ease); }
.selbox select { appearance: none; -webkit-appearance: none; padding: 0 38px 0 16px; cursor: pointer; }
.textbox input { width: 100%; padding: 0 14px; }
.selbox select:hover, .textbox input:hover { background: color-mix(in srgb, var(--on-surface) 5%, transparent); }
.selbox select:focus, .textbox input:focus { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary); }
.selbox select[disabled] { color: var(--on-surface-variant); cursor: not-allowed; }
.selbox .car { position: absolute; right: 10px; top: 50%; transform: translateY(-50%); pointer-events: none;
  color: var(--on-surface-variant); }
.selbox .car svg { width: 20px; height: 20px; }

/* ---- search bar ---- */
.search { display: flex; align-items: center; gap: 12px; background: var(--sc-lowest); border-radius: 999px;
  box-shadow: var(--shadow-1); padding: 0 8px 0 18px; height: 46px; margin: 4px 0 16px;
  color: var(--on-surface-variant); }
.search input { flex: 1; min-width: 0; border: none; outline: none; background: transparent;
  font-family: inherit; font-size: 14.5px; color: var(--on-surface); height: 100%; }
.search .btn { height: 34px; }
.shell .search { background: var(--glass); border: 1px solid var(--glass-stroke);
  box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.shell .search:focus-within { border-color: var(--primary); }

/* ---- banners ---- */
.banner { display: flex; gap: 12px; align-items: flex-start; border-radius: 16px; padding: 14px 18px;
  font-size: 14px; margin-bottom: 12px; }
.shell .banner { border: 1px solid color-mix(in srgb, currentColor 15%, transparent);
  box-shadow: inset 0 1px 0 var(--glass-edge); }
.banner svg.i { width: 20px; height: 20px; margin-top: 1px; flex: none; }
/* The message is one flex item: without this wrapper every <code> or <strong>
   inside it becomes its own flex item and the sentence breaks into columns. */
.banner > .msg { flex: 1; min-width: 0; }
.banner > .msg a { font-weight: 600; }
.banner.ok { background: var(--green-bg); color: var(--green-fg); }
.banner.error { background: var(--red-bg); color: var(--red-fg); }
.banner.info { background: var(--blue-bg); color: var(--blue-fg); }
.banner.warn { background: var(--amber-bg); color: var(--amber-fg); }
.banner .btn.tonal { background: color-mix(in srgb, currentColor 14%, transparent); color: inherit; }
.key { display: inline-flex; align-items: center; gap: 8px; background: var(--sc);
  border-radius: 8px; padding: 5px 12px; font-family: var(--mono); font-size: 12.5px;
  word-break: break-all; }

/* ---- stat tiles ---- */
.tiles { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin-bottom: 12px; }
.tiles.c3 { grid-template-columns: repeat(3, minmax(0, 1fr)); }
.tiles.c2 { grid-template-columns: repeat(2, minmax(0, 1fr)); }
.tile { background: var(--sc-lowest); border-radius: 24px; padding: 18px 20px; box-shadow: var(--shadow-1); }
.shell .tile { background: var(--glass); border: 1px solid var(--glass-stroke); border-radius: 26px;
  box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.tile .label { font-size: 12px; font-weight: 600; color: var(--on-surface-variant); letter-spacing: .025em; }
.tile .value { font-size: 30px; font-weight: 600; font-variant-numeric: proportional-nums;
  line-height: 1.25; margin-top: 2px; letter-spacing: -.02em; }
.tile .value .unit { font-size: 13px; font-weight: 500; color: var(--on-surface-variant); letter-spacing: 0; }
.tile .delta { font-size: 12.5px; color: var(--on-surface-variant); margin-top: 2px; }
/* The usage meter under a figure. A bar at or over its ceiling has to look
   different, because that is the moment the customer needs to notice it. */
.bar { height: 6px; border-radius: 3px; background: color-mix(in srgb, var(--on-surface) 10%, transparent);
  overflow: hidden; margin-top: 10px; }
.bar > span { display: block; height: 100%; border-radius: 3px; background: var(--primary); }
.bar.full > span { background: var(--error); }
@media (max-width: 919px) { .tiles, .tiles.c3 { grid-template-columns: 1fr 1fr; } }

/* ---- data tables ----
   Rows, not cards: a list of two hundred sites is scanned down a column, and
   fixed column widths are the whole reason a table beats cards here. No
   vertical rules and no zebra — a hairline between rows is enough. */
.tbl-wrap { overflow-x: auto; }
table.tbl { width: 100%; border-collapse: collapse; font-size: 13.5px; }
table.tbl thead th { font-size: 11px; font-weight: 600; letter-spacing: .06em;
  text-transform: uppercase; color: var(--on-surface-variant); opacity: .8;
  padding: 14px 16px 10px; text-align: left; white-space: nowrap;
  border-bottom: 1px solid var(--outline-variant); }
table.tbl tbody td { padding: 12px 16px; vertical-align: middle; border-top: 1px solid var(--outline-variant); }
table.tbl tbody tr:first-child td { border-top: 0; }
table.tbl tbody tr:hover { background: color-mix(in srgb, var(--on-surface) 3%, transparent); }
table.tbl td.num, table.tbl th.num { text-align: right; font-variant-numeric: tabular-nums; }
table.tbl td.end, table.tbl th.end { text-align: right; white-space: nowrap; }
table.tbl td .lead { display: block; font-size: 14.5px; font-weight: 600; letter-spacing: -.006em; }
table.tbl td a.lead { text-decoration: none; }
table.tbl tbody tr:hover a.lead { color: var(--primary); }
table.tbl td .sub { display: block; font-size: 12.5px; color: var(--on-surface-variant); }
table.tbl td.wrap { white-space: normal; overflow-wrap: anywhere; }
table.tbl td.empty-cell { padding: 32px 16px; text-align: center; color: var(--on-surface-variant); }

/* ---- empty state ---- */
.empty { text-align: center; padding: 52px 24px 56px; }
.empty .ic { margin: 0 auto 18px; width: 60px; height: 60px; border-radius: 20px;
  background: var(--primary-container); color: var(--on-primary-container); }
.empty .ic svg { width: 30px; height: 30px; }
.empty h2 { margin: 0 0 6px; font-size: 20px; font-weight: 600; }
.empty p { margin: 0 auto 20px; max-width: 46ch; color: var(--on-surface-variant); font-size: 14px; }

/* ---- plan cards ----
   M3 filled cards. The chosen one is outlined rather than recoloured, so the
   row still reads as one set of options. */
.plans { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 16px;
  margin-bottom: 12px; }
.plan { display: flex; flex-direction: column; gap: 4px; padding: 26px; border-radius: 28px;
  background: var(--sc-low); color: var(--on-surface); border: 1px solid var(--outline-variant);
  transition: background var(--dur) var(--ease), box-shadow var(--dur) var(--ease); }
.plan:hover { background: var(--sc-high); box-shadow: var(--shadow-1); }
.plan.on { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary); background: var(--sc-lowest); }
.shell .plan { background: var(--glass); border-color: var(--glass-stroke);
  box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.shell .plan:hover { background: var(--glass-strong); }
.shell .plan.on { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary), var(--glass-shadow); }
.plan h3 { margin: 0; font-size: 20px; font-weight: 600; letter-spacing: -.2px; color: var(--on-surface); }
.plan .price { font-size: 30px; font-weight: 600; letter-spacing: -.03em; line-height: 1.2; margin: 6px 0 2px; }
.plan .price span { font-size: 14px; font-weight: 500; color: var(--on-surface-variant); letter-spacing: 0; }
.plan .desc { margin: 4px 0 12px; font-size: 13.5px; color: var(--on-surface-variant); line-height: 1.55; }
.plan ul { list-style: none; padding: 0; margin: 0 0 18px; font-size: 13.5px;
  color: var(--on-surface-variant); }
.plan li { padding: 4px 0 4px 24px; position: relative; }
.plan li::before { content: ""; position: absolute; left: 0; top: 10px; width: 14px; height: 8px;
  border-left: 2px solid var(--primary); border-bottom: 2px solid var(--primary);
  transform: rotate(-45deg) scale(.9); transform-origin: left bottom; }
.plan .spacer { flex: 1; }
.plan .trial { margin: 0 0 10px; font-size: 12.5px; font-weight: 600; color: var(--primary); }
.plan .btn { width: 100%; }

/* ---- feature cards, and the public hero ---- */
.hero { text-align: center; padding: 56px 8px 36px; }
.hero h1 { font-family: var(--display); font-optical-sizing: auto; margin: 0 0 10px;
  font-size: clamp(30px, 5vw, 44px); font-weight: 600; letter-spacing: -.03em; line-height: 1.1; }
.hero p { margin: 0 auto; max-width: 54ch; font-size: 17px; color: var(--on-surface-variant); }
.feature-grid { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 16px; margin-top: 28px; }
.feature { display: flex; flex-direction: column; align-items: flex-start; gap: 14px; min-width: 0;
  padding: 26px; border-radius: 28px; background: var(--sc-low); border: 1px solid var(--outline-variant); }
.feature .ic { width: 52px; height: 52px; border-radius: 17px; }
.feature .ic svg { width: 26px; height: 26px; }
.feature h3 { margin: 0 0 8px; font-size: 17px; font-weight: 600; letter-spacing: -.1px; }
.feature p { margin: 0; color: var(--on-surface-variant); font-size: 13.5px; line-height: 1.6; }
@media (max-width: 1100px) { .feature-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 700px) { .feature-grid { grid-template-columns: minmax(0, 1fr); } }

/* ---- centred auth pages ---- */
.auth { min-height: 100vh; display: grid; place-items: center; padding: 24px; position: relative;
  overflow: hidden; }
.auth .blob { position: absolute; border-radius: 50%; filter: blur(90px); opacity: .45; pointer-events: none; }
.auth .b1 { width: 420px; height: 420px; background: var(--pink-bg); top: -140px; left: -120px; }
.auth .b2 { width: 380px; height: 380px; background: var(--blue-bg); bottom: -140px; right: -100px; }
.auth .b3 { width: 300px; height: 300px; background: var(--purple-bg); bottom: -80px; left: 18%; opacity: .35; }
/* The appearance switcher on a page with no bar to put it in. Above the blobs,
   which are `pointer-events: none` but painted later in the source. */
.auth-top { position: absolute; top: 16px; right: 16px; z-index: 2; }
.auth-box { width: min(420px, 100%); position: relative; animation: rise .5s var(--ease) both; }
.auth-logo { font-family: Georgia, 'Iowan Old Style', serif; font-style: italic; font-size: 54px; line-height: 1;
  position: relative; width: 60px; height: 64px; border-radius: 20px 20px 20px 6px;
  background: var(--primary); color: var(--on-primary); display: grid; place-items: center; margin: 0 auto 20px; }
.auth-logo span { position: absolute; font-family: var(--font); font-style: normal; font-weight: 600;
  font-size: 22px; line-height: 1; right: 5px; top: 4px; }
.auth-box h1 { text-align: center; font-family: var(--display); font-optical-sizing: auto;
  font-size: 31px; line-height: 1.15; font-weight: 600; letter-spacing: -.024em; margin: 0 0 9px; }
.auth-box .sub { text-align: center; color: var(--on-surface-variant); font-size: 14px; margin: 0 0 24px; }
.auth-box .card { padding: 26px; }
.auth-box .btn { width: 100%; height: 46px; font-size: 15px; margin-top: 4px; }
.auth-foot { margin: 20px 0 0; text-align: center; font-size: 13.5px; color: var(--on-surface-variant); }
.auth-foot a { color: var(--primary); font-weight: 600; text-decoration: none; }
.auth-foot a:hover { text-decoration: underline; }

/* ---- a top bar, for the pages with no rail ---- */
.topbar { display: flex; align-items: center; gap: 16px; padding: 14px 24px; flex-wrap: wrap;
  border-bottom: 1px solid color-mix(in srgb, var(--outline-variant) 55%, transparent); }
.topbar .brand { min-height: 0; margin: 0; padding: 4px 8px; }
.topbar .brand-mark { width: 30px; height: 32px; font-size: 28px; border-radius: 10px 10px 10px 3px; }
.topbar .brand-mark span { font-size: 11px; right: 2px; top: 1px; }
.topbar .brand b { font-size: 17px; }
.topbar nav { margin-left: auto; display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.topbar nav a { text-decoration: none; color: var(--on-surface-variant); font-size: 13.5px;
  font-weight: 500; padding: 8px 14px; border-radius: 999px; }
.topbar nav a:hover { background: color-mix(in srgb, var(--on-surface) 6%, transparent); color: var(--on-surface); }
.topbar nav a.cta { background: var(--primary); color: var(--on-primary); font-weight: 600; }
.topbar nav a.cta:hover { box-shadow: var(--shadow-1); background: var(--primary); }

/* ---- footnote and pager ---- */
.footnote { color: var(--on-surface-variant); font-size: 13px; margin: 28px 0 0; line-height: 1.6; }
.pager { display: flex; align-items: center; gap: 12px; margin: 16px 0 4px; font-size: 13px;
  color: var(--on-surface-variant); }

/* ---- entrance motion ---- */
@keyframes rise { from { opacity: 0; transform: translateY(14px); } }
.rise { animation: rise .45s var(--ease) both; animation-delay: calc(var(--i, 0) * 70ms); }
@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after { animation: none !important; transition: none !important; }
}

/* ---- responsive: the rail narrows in three stages ----
   Same stages as the Click dashboard. Under 1200px the column tightens;
   under 950px it drops to an 80px icon rail; under 650px it becomes a top
   strip. The content rules at 919px are kept where they were: losing the
   rail's width is a gain for the content, not a loss, so they only answer
   to the viewport. */
@media (max-width: 1200px) {
  .shell { --rail-w: 216px; }
  .rail { padding: 24px 12px 14px; }
  .brand { padding: 8px 10px; margin-bottom: 32px; gap: 10px; }
  .brand-mark { width: 36px; height: 39px; font-size: 33px; border-radius: 12px 12px 12px 4px; }
  .brand-mark span { font-size: 14px; right: 2px; top: 2px; }
  .brand b { font-size: 23px; }
  .brand .tag { letter-spacing: 3px; }
  .nav-item { padding: 9px 12px; gap: 12px; }
}
@media (max-width: 919px) {
  .content { padding: 0 16px 48px; }
  .page-head { flex-wrap: wrap; }
  .grid2 { grid-template-columns: 1fr; }
}
/* Icon rail: the tabs keep their 44px footprint as round targets, and the
   labels stay in the accessibility tree — only sighted users lose them. */
@media (min-width: 651px) and (max-width: 950px) {
  .shell { --rail-w: 80px; }
  .rail { padding: 22px 10px 14px; align-items: center; }
  .rail .nav-scroll { width: 100%; margin: 0; padding: 0; overflow-x: visible; }
  .brand { padding: 8px; margin: 0 0 24px; gap: 0; justify-content: flex-start; }
  .brand .brand-name { display: none; }
  .rail-search { margin: 0 0 14px; width: 44px; height: 44px; }
  .rail-search button { position: static; width: 44px; height: 44px; background: var(--glass-hover); border: 1px solid var(--glass-stroke); }
  .rail-search input { display: none; }
  .brand-mark { width: 38px; height: 41px; font-size: 35px; }
  .nav-item { width: 44px; height: 44px; padding: 0; margin: 4px auto; gap: 0; justify-content: center; }
  .nav-item .nav-label { position: absolute; width: 1px; height: 1px; overflow: hidden;
    clip: rect(0 0 0 0); white-space: nowrap; }
  .rail-foot { width: 100%; padding: 6px 0; }
  .who { flex-direction: column; gap: 8px; padding: 2px 0; }
  .who-link { margin: 0; padding: 2px; }
  .who-link > div { display: none; }
  /* The popover is wider than the rail here. It opens upward from the
     foot, as on the full rail, but at its own width over the content. */
  .rail .theme-menu .pop { left: 0; right: auto; width: 220px; }
}
/* The compact navigation keeps each destination visible on phones. */
@media (max-width: 650px) {
  .shell { flex-direction: column; }
  .rail { position: static; display: grid; grid-template-columns: minmax(0,1fr) auto;
    align-items: center; width: 100%; height: auto; padding: 9px;
    border-right: 0; border-bottom: 1px solid var(--glass-stroke); }
  .rail > .brand { padding: 5px; margin: 0; gap: 8px; }
  .rail .brand-mark { width: 32px; height: 35px; font-size: 30px; border-radius: 10px 10px 10px 3px; }
  .rail .brand-mark span { font-size: 12px; right: 2px; top: 1px; }
  .rail .brand b { font-size: 20px; }
  .rail .brand .tag { font-size: 8px; letter-spacing: .18em; margin-top: 2px; }
  .rail-search { grid-column: 1 / -1; margin: 8px 2px 0; }
  .rail .nav-scroll { grid-column: 1 / -1; display: grid; grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 4px; margin: 7px 0 0; padding: 2px; overflow: visible; }
  .rail .nav-scroll:has(> .nav-item:nth-of-type(5):last-of-type) { grid-template-columns: repeat(5, minmax(0, 1fr)); }
  .rail .nav-item { flex-direction: column; justify-content: center; gap: 3px; min-height: 46px;
    margin: 0; padding: 4px 1px; border-radius: 13px; font-size: clamp(10.5px, 3vw, 12.5px); }
  .rail .nav-item .ic { width: 22px; height: 22px; border-radius: 7px; }
  .rail .nav-item .ic svg { width: 14px; height: 14px; }
  .rail .nav-item .nav-label { flex: initial; max-width: 100%; }
  .rail-foot { grid-column: 2; grid-row: 1; margin: 0; padding: 3px; }
  .rail .who { gap: 2px; padding: 0; }
  .rail .who-link { flex: none; margin: 0; padding: 3px; }
  .rail .who-link > div { display: none; }
  .rail .theme-menu { position: relative; }
  .rail .theme-menu .pop { top: calc(100% + 10px); bottom: auto; left: auto; right: 0; width: 220px; }
  .shell .content { padding-inline: 12px; padding-top: 12px; }
  .shell .page-head { position: relative; top: auto; padding: 13px 15px; gap: 10px; border-radius: 20px; }
}
@media (max-width: 639px) {
  .tiles, .tiles.c3, .tiles.c2 { grid-template-columns: 1fr; }
  .page-head { padding: 16px 2px 12px; }
  .page-head .actions { margin-left: 0; width: 100%; justify-content: flex-start; }
  .rows .row { flex-wrap: wrap; gap: 10px 12px; padding: 12px 16px; align-items: flex-start; }
  .rows .row .body { flex: 1 1 calc(100% - 52px); min-width: 0; order: 2; }
  .rows .row > .ic, .rows .row > .avatar { order: 1; margin-top: 1px; }
  .rows .row .title, .rows .row .detail { white-space: normal; overflow-wrap: anywhere; }
  .trailing { order: 3; flex: 1 1 100%; margin-left: 0; padding-left: 52px; justify-content: flex-start; }
  .rows .row:not(:has(> .ic)):not(:has(> .avatar)) .trailing { padding-left: 0; }
  .rows .row + .row::before { left: 20px; }
  .confirm .pop { right: auto; left: 0; }
  /* In a row the trailing buttons wrap to their own line, and a 320px popover
     anchored to one of them runs off the right of a phone screen. Anchor it to
     the row instead — the row is already the positioning context, and its width
     is the card's. */
  .rows .row .confirm { position: static; }
  .rows .row .confirm .pop { left: 16px; right: 16px; width: auto; }
  .plans { grid-template-columns: 1fr; }
}
/* Settings follow the CMS directory: compact links, then one focused editor. */
.settings-directory .row:focus-visible { outline: 2px solid var(--primary); outline-offset: -3px; }
.settings-head .settings-back svg { transform: rotate(180deg); }
.settings-editor .row { scroll-margin-top: 112px; }
.settings-editor .row:target { background: color-mix(in srgb, var(--primary) 8%, transparent); }
.rows.settings .textbox { width: min(300px, 40vw); }
.rows.settings .textbox input { width: 100%; }
@media (max-width: 760px) { .rows.settings .textbox { width: 100%; } }
.tbl td.pick, .tbl th:first-child:empty { width: 44px; padding-right: 0; }
.pick input, .tick input, .choice input[type=radio] { flex: none; width: 18px; height: 18px; accent-color: var(--primary); }
.bulk { margin-top: 12px; }
.bulk .tick { margin-top: 16px; }
.choices { display: grid; gap: 10px; }
.choice { display: flex; gap: 14px; align-items: flex-start; padding: 14px 16px; border: 1px solid var(--outline-variant);
  border-radius: 16px; cursor: pointer; }
.choice:has(input[type=radio]:checked) { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary); }
.choice input[type=radio] { margin: 2px 0 0; }
.choice > span, .choice > label > span { flex: 1; min-width: 0; }
/* One with fields of its own. They stand next to its label and not in it, so
   that each has only the label that is its own. */
div.choice { display: block; padding: 0; cursor: auto; }
.choice > label { display: flex; gap: 14px; align-items: flex-start; padding: 14px 16px; cursor: pointer; }
.choice b { display: block; font-weight: 600; }
.choice b + span { font-size: 14px; color: var(--on-surface-variant); }
.choice .under { padding: 6px 16px 16px 48px; }
.choice .under .field:last-child { margin-bottom: 0; }
@media (max-width: 639px) { .choice .under { padding-left: 16px; } }
.choice:not(:has(input[type=radio]:checked)) .under { display: none; }
.build > .btn { margin-top: 20px; }
.more { margin-top: 18px; }
.more > summary { cursor: pointer; font-weight: 600; }
.tick-list { display: grid; grid-template-columns: repeat(auto-fill, minmax(190px, 1fr)); gap: 10px; margin-top: 14px; }
.tick { display: flex; gap: 10px; align-items: center; cursor: pointer; }
.theme-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(170px, 1fr)); gap: 14px; max-height: 560px; overflow: auto; padding: 4px; }
/* Positioned, or the hidden radio is placed outside the list that scrolls, and
   choosing a theme further down scrolls the card it is in to nothing. */
.theme-pick { position: relative; display: block; padding: 8px 8px 12px; border: 1px solid var(--outline-variant); border-radius: 16px; cursor: pointer; }
.theme-pick:has(input:checked) { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary); }
.theme-pick:focus-within { outline: 2px solid var(--primary); outline-offset: 2px; }
.theme-pick input { position: absolute; opacity: 0; width: 1px; height: 1px; }
.theme-pick b { display: block; margin: 8px 6px 0; font-weight: 600; }
.theme-pick > span:last-child { display: block; margin: 0 6px; font-size: 13px; color: var(--on-surface-variant); }
.shot { display: block; aspect-ratio: 16 / 10; border-radius: 10px; overflow: hidden; background: var(--sc-high); }
.shot img { display: block; width: 100%; height: 100%; object-fit: cover; object-position: top; }
.theme-cards { display: grid; grid-template-columns: repeat(auto-fill, minmax(260px, 1fr)); gap: 16px; }
.theme-card { display: flex; flex-direction: column; background: var(--glass, var(--sc-lowest)); border: 1px solid var(--outline-variant);
  border-radius: 22px; padding: 10px 10px 14px; }
.theme-card .about { display: grid; grid-template-columns: 1fr auto; gap: 2px 10px; padding: 12px 8px 0; }
.theme-card b { font-weight: 600; }
.theme-card .price { font-size: 14px; color: var(--on-surface-variant); }
.theme-card .kind, .theme-card .line { grid-column: 1 / -1; font-size: 13.5px; color: var(--on-surface-variant); }
.theme-card .do { display: flex; flex-wrap: wrap; gap: 6px; padding: 12px 6px 0; margin-top: auto; }
.wide { width: 100%; margin-top: 16px; padding: 12px; border: 1px solid var(--outline-variant); border-radius: 12px;
  background: transparent; color: inherit; font-size: 13px; }
.ssl-upload { margin-top: 12px; }
.ssl-upload > summary { display: flex; align-items: center; gap: 16px; cursor: pointer; list-style: none; }
.ssl-upload > summary::-webkit-details-marker { display: none; }
.ssl-upload > summary .body { flex: 1; }
.ssl-upload > summary b { display: block; font-weight: 600; }
.ssl-upload > summary .hint { display: block; margin-top: 2px; }
.ssl-upload > summary > svg { width: 22px; height: 22px; flex: none; transition: transform .2s; }
.ssl-upload[open] > summary > svg { transform: rotate(45deg); }
.ssl-upload form { margin-top: 24px; }
.ssl-upload textarea { font-family: var(--mono, ui-monospace, Menlo, monospace); font-size: 13px; }
.ssl-file { margin: -6px 0 24px; font-size: 14px; }
.ssl-file .hint { margin: 6px 0 0; }
.ssl-file input { font-family: inherit; color: var(--on-surface-variant); max-width: 100%; }
.ssl-file input::file-selector-button { font: inherit; font-size: 13px; font-weight: 600; color: var(--on-surface);
  background: var(--sc-high); border: 0; border-radius: 100px; padding: 8px 16px; margin-right: 12px; cursor: pointer; }
.settings-providers details { scroll-margin-top: 112px; }
.settings-providers details + details, .settings-providers details[open] > .rows { border-top: 1px solid var(--outline-variant); }
.settings-providers summary.row { cursor: pointer; flex-wrap: nowrap; align-items: center; }
.settings-providers summary::-webkit-details-marker { display: none; }
.settings-providers summary:focus-visible { outline: 2px solid var(--primary); outline-offset: -3px; }
.settings-providers summary > svg { width: 20px; height: 20px; flex: none; order: 3; color: var(--on-surface-variant); }
.settings-providers details[open] > summary > svg { transform: rotate(180deg); }
.settings-search-reset { margin: -6px 18px 16px; font-size: 13px; }
.settings-search-reset a { color: var(--primary); }
@media (max-width: 639px) {
  .settings-directory.rows .row, .settings-directory .rows .row { flex-wrap: nowrap; align-items: center; }
  .settings-directory.rows .row .body, .settings-directory .rows .row .body { flex: 1; }
  .settings-directory.rows .row .trailing, .settings-directory .rows .row .trailing { flex: none; padding: 0; margin-left: auto; }
  .shell .settings-head { position: sticky; top: 8px; display: grid; align-items: center;
    grid-template-columns: auto minmax(0, 1fr) auto; gap: 8px; }
  .settings-head .heading .sub { display: none; }
  .settings-head .actions { width: auto; margin: 0; }
  .settings-head .actions .btn { height: 36px; padding-inline: 13px; }
  .settings-head .settings-back { width: 32px; height: 32px; }
  .settings-editor .row, .settings-providers details { scroll-margin-top: 84px; }
  .settings-editor .textbox { width: 100%; }
  .settings-editor .textbox input { max-width: none; }
}

/* The tools on a site's page. */
.notes { margin-top: 8px; font-size: 13.5px; }
.notes > summary { cursor: pointer; color: var(--primary); font-weight: 600; }
.notes ul { margin: 8px 0 0; padding-left: 18px; line-height: 1.7; }
.notes > .card { margin-top: 12px; }
.choice.on { border-color: var(--primary); box-shadow: inset 0 0 0 1px var(--primary); }
a.choice { text-decoration: none; color: inherit; }
a.choice:hover { background: color-mix(in srgb, var(--on-surface) 4%, transparent); }
a.choice:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.field + .hint { margin: -8px 0 18px; }
.card .hint + .btn, .card .hint + .btns { margin-top: 18px; }
.field + .hint + .btn { margin-top: 0; }
.card .tick-list + .hint { margin-top: 16px; }
table.tbl td.end > .btn { vertical-align: middle; }
.starts { margin-bottom: 18px; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); }
.ticks-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(190px, 1fr)); gap: 4px 16px; margin-bottom: 8px; }
.steps { margin: 0 0 14px; padding-left: 20px; line-height: 1.75; font-size: 14.5px; }
.steps + .hint { margin: 0 0 22px; }
.steps + .hint svg { width: 15px; height: 15px; vertical-align: -2px; }
.card .flat { margin: 0; font-size: 14.5px; line-height: 1.6; }
.card-in { padding: 20px; border-top: 1px solid var(--outline-variant); }
.lead-in h2 { margin: 0 0 8px; font-size: 20px; font-weight: 600; }
.lead-in p { margin: 0 0 14px; max-width: 64ch; line-height: 1.6; color: var(--on-surface-variant); }
.lead-in .plain { margin: 0 0 22px; padding-left: 20px; line-height: 1.8; color: var(--on-surface-variant); }
.btns { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 18px; }
.tick.spaced { margin: 18px 0 4px; }
code.long { overflow-wrap: anywhere; white-space: normal; }
.file { display: block; }
.file > span { display: block; margin-bottom: 8px; font-size: 13px; font-weight: 600; }
.file input { font-family: inherit; color: var(--on-surface-variant); max-width: 100%; }
.file input::file-selector-button { font: inherit; font-size: 13px; font-weight: 600; color: var(--on-surface);
  background: var(--sc-high); border: 0; border-radius: 100px; padding: 9px 18px; margin-right: 12px; cursor: pointer; }
.sub.bad { color: var(--error) !important; }
.log-bar { display: flex; flex-wrap: wrap; gap: 12px; align-items: center; margin: 0 0 16px; padding: 16px 18px; }
.log-bar .field { margin: 0; flex: 1 1 240px; min-width: 0; }
.log-bar .field.fixed { flex: 0 1 220px; }
.log-do { display: flex; margin-left: auto; }
pre.log { margin: 0; padding: 16px 18px; max-height: 640px; overflow: auto; font: 12.5px/1.7 var(--mono, ui-monospace, Menlo, monospace);
  white-space: pre-wrap; overflow-wrap: anywhere; }
pre.log:focus-visible { outline: 2px solid var(--primary); outline-offset: -3px; }
pre.log .error { color: var(--red-fg); }
pre.log .warn { color: var(--amber-fg); }
.uptime { margin-top: 12px; }
.uptime-head { display: flex; flex-wrap: wrap; gap: 4px 14px; align-items: baseline; margin-bottom: 14px; }
.uptime-head b { font-weight: 600; }
.uptime-head span { font-size: 13.5px; }
.uptime-bars { display: flex; gap: 3px; height: 34px; }
.uptime-bars span { flex: 1; border-radius: 3px; background: var(--sc-high); }
.uptime-bars .ok { background: var(--viz-3); }
.uptime-bars .warn { background: var(--viz-4); }
.uptime-bars .bad { background: var(--error); }
table.tbl td.at { white-space: nowrap; }
table.tbl td.path { min-width: 220px; }
table.tbl.data td { max-width: 320px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
table.tbl.data thead a { color: inherit; text-decoration: none; }
table.tbl.data thead a:hover { color: var(--primary); }
table.tbl td.whole { white-space: pre-wrap; }
.pager { display: flex; gap: 14px; align-items: center; margin-top: 14px; }
.nav-item .seg-count { background: var(--primary); color: var(--on-primary); }
.check { display: flex; gap: 10px; align-items: baseline; font-size: 14.5px; line-height: 1.5; padding: 5px 0; cursor: pointer; }
.check input { width: 17px; height: 17px; accent-color: var(--primary); flex: none; transform: translateY(3px); }
.check b { font-weight: 600; }
.card-title { margin: 0 0 6px; font-size: 16px; font-weight: 600; }
.card-title + .hint { margin: 0 0 16px; }
.checks { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 2px 22px; margin: 4px 0 20px; }
.card.narrow { max-width: 520px; }
.card .flat + .btn, .card .flat + .field, .card .flat + form, .card .flat + .grid2 { margin-top: 16px; }
.card .flat + .hint { margin-top: 10px; }
.card.padded > form > .flat { margin-bottom: 16px; }
.qr { width: 208px; margin: 18px auto 12px; border-radius: 14px; overflow: hidden; background: #fff; }
.qr svg { display: block; width: 100%; height: auto; }
.qr ~ form { margin-top: 20px; }
pre.snippet { margin: 12px 0 14px; padding: 14px 16px; max-height: 420px; overflow: auto; border-radius: 12px; background: var(--sc-high);
  font: 12.5px/1.65 var(--mono, ui-monospace, Menlo, monospace); user-select: all; }
.by-hand > summary { cursor: pointer; font-weight: 600; }
.by-hand > .steps { margin-top: 14px; }
.hint.keep { display: flex; gap: 8px; align-items: center; margin: 10px 0 4px; }
.folder-at { display: inline-flex; align-items: center; height: 40px; padding: 0 12px; margin-right: 14px; border: 1px solid var(--outline); border-radius: 10px;
  font-size: 14px; color: var(--on-surface-variant); }
.folder-at:focus-within { border-color: var(--primary); outline: 1px solid var(--primary); }
.folder-at input { width: 130px; border: 0; background: none; outline: 0; font: inherit; color: var(--on-surface); padding: 0 0 0 2px; }
pre.codes { margin: 16px 0 20px; padding: 16px 18px; border-radius: 14px; background: var(--sc-high); font: 15px/1.9 var(--mono, ui-monospace, Menlo, monospace);
  white-space: pre-wrap; overflow-wrap: anywhere; user-select: all; }
.auth form + form, .auth form + p + form { margin-top: 12px; }
.hint.bad { color: var(--error); }
.roles { margin: 4px 0 8px; padding-left: 20px; font-size: 14px; line-height: 1.7; color: var(--on-surface-variant); }
.roles b { color: var(--on-surface); font-weight: 600; }
.talk { display: grid; gap: 12px; margin-bottom: 18px; }
.say { justify-self: start; max-width: min(760px, 92%); border-radius: 18px; padding: 14px 18px; background: var(--glass-strong); border: 1px solid var(--glass-stroke); }
.say.ours { justify-self: end; background: var(--secondary-container); color: var(--on-secondary-container); }
.say.note { justify-self: end; background: var(--amber-bg); color: var(--amber-fg); }
.say header { display: flex; flex-wrap: wrap; gap: 4px 12px; align-items: baseline; margin-bottom: 6px; font-size: 13px; }
.say header b { font-weight: 600; }
.say header span { opacity: .75; }
.say .body { white-space: pre-wrap; overflow-wrap: anywhere; line-height: 1.6; font-size: 14.5px; }
.say .body a { color: inherit; }
.actions > form { margin: 0; }
p.actions, div.actions { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
.card p.actions, .card div.actions { margin-top: 4px; }
.tbl .line { display: block; font-size: 13px; }
.incident { margin-bottom: 14px; }
.incident ul { list-style: none; margin: 14px 0 0; padding: 0; display: grid; gap: 14px; font-size: 14.5px; }
.incident p { line-height: 1.6; }
.incident li p { margin: 4px 0 0; }
.banner .msg p { margin: 6px 0; }
.levels { display: grid; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); gap: 4px 18px; margin: 14px 0; }
.levels label { display: flex; justify-content: space-between; align-items: center; gap: 12px; font-size: 14px; }
td details summary { cursor: pointer; }
/* ---- modules and settings: the CMS's tool cards, bars and directory ---- */
.tool-grid { display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 12px; margin-top: 0; }
.tool-card { display: flex; flex-direction: column; gap: 9px; min-width: 0; padding: 14px 14px 13px;
  border-radius: 18px; background: var(--glass); color: var(--on-surface); text-decoration: none;
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge);
  transition: background .2s var(--ease), box-shadow .2s var(--ease), transform .2s var(--ease); }
.tool-card:hover { background: var(--glass-strong); transform: translateY(-2px);
  box-shadow: var(--glass-shadow-lift), inset 0 1px 0 var(--glass-edge); }
@media (prefers-reduced-motion: reduce) { .tool-card:hover { transform: none; } }
.tool-card:focus-visible { outline: 3px solid var(--primary); outline-offset: 4px; }
.tool-top { display: flex; align-items: center; gap: 11px; min-width: 0; min-height: 40px; }
.tool-card .tool-top .ic { flex: none; width: 38px; height: 38px; border-radius: 12px; }
.tool-card .tool-top .ic svg { width: 20px; height: 20px; }
.tool-card h2 { margin: 0; min-width: 0; font-size: 14.2px; font-weight: 600; line-height: 1.3; letter-spacing: -.1px; text-wrap: balance; }
a.tool-card:hover h2 { color: var(--primary); }
.tool-text p { margin: 0; color: var(--on-surface-variant); font-size: 12.5px; line-height: 1.45;
  display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2; line-clamp: 2; overflow: hidden; }
.tool-state { display: flex; align-items: center; gap: 7px; margin-top: auto; padding-top: 2px; font-size: 12px; font-weight: 500;
  color: var(--on-surface-variant); min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.tool-state i { flex: none; width: 7px; height: 7px; border-radius: 50%;
  background: color-mix(in srgb, var(--on-surface-variant) 45%, transparent); }
.tool-state.on i { background: #2E9D5B; box-shadow: 0 0 0 3px color-mix(in srgb, #2E9D5B 22%, transparent); }
.tool-state { padding-left: 3px; }
@media (max-width: 1400px) { .tool-grid { grid-template-columns: repeat(4, minmax(0, 1fr)); } }
@media (max-width: 1180px) { .tool-grid { grid-template-columns: repeat(3, minmax(0, 1fr)); } }
@media (max-width: 860px) { .tool-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 560px) {
  .tool-grid { gap: 10px; }
  .tool-card { padding: 13px 12px 12px; }
  .tool-card .tool-top { flex-direction: column; align-items: flex-start; gap: 10px; }
  .tool-card h2 { overflow-wrap: anywhere; hyphens: auto; }
  .tool-card .tool-state { align-items: baseline; white-space: normal; overflow: visible; line-height: 1.35; }
}
.set-groups { columns: 2; column-gap: 16px; margin: 18px 0 16px; }
.set-groups .set-group:last-child, .set-group.danger { margin-bottom: 0; }
.set-group { break-inside: avoid; display: flow-root; margin: 0 0 16px; padding: 6px; border-radius: 24px;
  background: var(--glass); border: 1px solid var(--glass-stroke);
  box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.set-group h2 { margin: 12px 14px 8px; font-family: var(--display); font-size: 17px; font-weight: 600; letter-spacing: -.01em; }
.set-row { display: flex; align-items: center; gap: 14px; padding: 10px 12px; border-radius: 17px;
  color: var(--on-surface); text-decoration: none; transition: background .16s var(--ease); }
.set-row:hover { background: color-mix(in srgb, var(--on-surface) 5%, transparent); }
.set-row:focus-visible { outline: 2px solid var(--primary); outline-offset: -2px; }
.set-row .ic { flex: none; width: 42px; height: 42px; border-radius: 13px; }
.set-row .ic svg.i { width: 21px; height: 21px; }
.set-text { flex: 1; min-width: 0; display: grid; gap: 1px; }
.set-text b { font-size: 14.8px; font-weight: 600; }
.set-text > span { font-size: 12.8px; color: var(--on-surface-variant); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.set-row:hover b { color: var(--primary); }
.set-row > svg.i { flex: none; width: 20px; height: 20px; color: var(--on-surface-variant); opacity: .45;
  transition: transform .2s var(--ease), opacity .2s var(--ease); }
.set-row:hover > svg.i { opacity: 1; transform: translateX(2px); }
@media (max-width: 1000px) { .set-groups { columns: 1; } }
.set-group.found { margin-top: 18px; }
/* The dashboard, as in the CMS: figures across the top, then two columns. */
.dash .page-head { padding: 26px calc(var(--gutter, 24px) + 4px) 18px; }
.dash .page-head h1 { font-family: var(--display); font-size: 31px; font-weight: 600;
  letter-spacing: -.4px; line-height: 1.12; }
.dash .page-head .sub { font-size: 13px; letter-spacing: .01em; margin-top: 5px; }

.dash .page-head .btn { height: 40px; }
.dash .page-head .btn:not(.tonal):not(.text) {
  background: linear-gradient(180deg, color-mix(in srgb, #fff 16%, var(--primary)), var(--primary));
  box-shadow: inset 0 1px 0 rgba(255,255,255,.4), 0 8px 18px -10px rgba(62,7,29,.7); }
.dash .page-head .btn.tonal { background: var(--glass-strong); color: var(--on-secondary-container);
  border: 1px solid var(--glass-stroke); box-shadow: inset 0 1px 0 var(--glass-edge); }
.dash .page-head .btn.tonal:hover { background: var(--secondary-container); }

.dash-grid { display: grid; grid-template-columns: minmax(0, 1.62fr) minmax(0, 1fr); gap: 16px; align-items: start; }
.dash-grid:has(.dash-side:empty) { grid-template-columns: minmax(0, 1fr); }
.dash-main, .dash-side { display: grid; gap: 16px; min-width: 0; }
.dash-side:empty { display: none; }
.dash-card { min-width: 0; padding: 6px; border-radius: 26px; background: var(--glass);
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.dash-head { display: flex; align-items: center; gap: 12px; min-height: 34px; padding: 10px 10px 6px 14px; }
.dash-head h2 { margin: 0; font-family: var(--display); font-size: 18px; font-weight: 600; letter-spacing: -.012em; }

.dash .rows .row { padding: 11px 10px 11px 12px; gap: 14px; border-radius: 18px; min-height: 0; border: 0; }
.dash .rows .row + .row::before { left: 68px; right: 12px; background: color-mix(in srgb, var(--on-surface) 9%, transparent); }
.dash .rows .row:hover { background: color-mix(in srgb, var(--on-surface) 5%, transparent); }
.dash .rows .row:hover::before, .dash .rows .row:hover + .row::before { opacity: 0; }
.dash .rows .row .title { font-size: 14.8px; font-weight: 600; letter-spacing: -.1px; }
.dash .rows .row .detail { font-size: 12.8px; line-height: 1.45; }
.dash .rows .row > .ic { width: 42px; height: 42px; border-radius: 13px; }
.dash .rows .row .trailing > svg.i { opacity: .45; }
.dash .rows .row:hover .trailing > svg.i { opacity: 1; }
.dash-side .rows .row { align-items: flex-start; }
.dash-side .rows .row .trailing { align-self: center; }
.dash-side .rows .row .trailing > svg.i, .dash-side .dash-tool { display: none; }
.dash-side .rows .row .title, .dash-side .rows .row .detail { white-space: normal; }
.dash-side .rows .row .trailing .btn { height: 34px; padding: 0 12px; }

.dash-figures { grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 14px; margin: 4px 0 16px; }
.dash-figures .tile { padding: 17px 18px 16px; }
.dash .tile .label { font-size: 13px; font-weight: 500; letter-spacing: 0; text-transform: none; color: var(--on-surface-variant); }
.dash .tile .value { font-family: var(--display); font-optical-sizing: auto; font-size: 35px; font-weight: 600; letter-spacing: -.02em;
  line-height: 1.1; margin: 9px 0 5px; }
.dash .tile .delta { font-size: 12.5px; }
.dash-tile { transition: transform var(--dur) var(--ease); }
.dash-tile:hover { transform: translateY(-2px); }
.dash-tile:hover .label { color: var(--primary); }
@media (prefers-reduced-motion: reduce) { .dash .tile:hover, .dash-tile:hover { transform: none; } }

.dash-more { margin-left: auto; display: inline-flex; align-items: center; gap: 1px; flex: none; height: 30px; padding: 0 6px 0 11px;
  border-radius: 999px; font-size: 12.8px; font-weight: 600; color: var(--primary); text-decoration: none; white-space: nowrap;
  transition: background var(--dur) var(--ease); }
.dash-more:hover { background: color-mix(in srgb, var(--primary) 10%, transparent); }
.dash-more svg.i { width: 16px; height: 16px; }
.dash-note { margin-left: auto; padding-right: 6px; font-size: 12.5px; color: var(--on-surface-variant); white-space: nowrap; flex: none; }
.dash-say { margin: 0; padding: 4px 14px 16px; font-size: 13.5px; line-height: 1.5; color: var(--on-surface-variant); }

.dash-week { list-style: none; display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); margin: 0; padding: 6px 12px 12px; }
.dash-week li { position: relative; display: grid; gap: 8px; justify-items: center; text-align: center; }
.dash-col { display: flex; flex-direction: column; justify-content: flex-end; align-items: center; gap: 5px; width: 100%; height: 148px;
  border-bottom: 1px solid color-mix(in srgb, var(--on-surface) 16%, transparent); border-radius: 0; }
.dash-col b { font-size: 12.5px; font-weight: 600; color: var(--on-surface); font-variant-numeric: tabular-nums; }
.dash-col b[hidden] { display: none; }
.dash-col i { width: 24px; height: calc(var(--h) * 122px); border-radius: 4px 4px 0 0;
  background: color-mix(in srgb, var(--primary) 62%, var(--surface)); transition: background .16s var(--ease); }
.dash-week .today .dash-col i, .dash-week li:hover .dash-col i { background: var(--primary); }
.dash-day { font-size: 12.5px; color: var(--on-surface-variant); }
.dash-week .today .dash-day { font-weight: 600; color: var(--on-surface); }
.dash-tip { position: absolute; z-index: 3; left: 50%; bottom: calc(100% - 118px); translate: -50% 0; display: grid; gap: 1px; padding: 8px 12px;
  border-radius: 12px; font-size: 12px; white-space: nowrap; color: var(--on-surface-variant); background: var(--glass-strong);
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow-lift); opacity: 0; pointer-events: none; transition: opacity .14s var(--ease); }
.dash-tip b { font-size: 13px; color: var(--on-surface); }
.dash-week li:hover .dash-tip { opacity: 1; }
.dash-week li:first-child .dash-tip { left: 0; translate: 0 0; }
.dash-week li:last-child .dash-tip { left: auto; right: 0; translate: 0 0; }

.dash-tiles { grid-template-columns: repeat(auto-fill, minmax(170px, 1fr)); }
.dash-tile { position: relative; display: block; color: inherit; text-decoration: none; border-radius: 26px; }
.dash-tile:hover { text-decoration: none; }
.dash-tile .tile { height: 100%; box-sizing: border-box; }
.dash-tile:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.dash-tile-ic.ic { position: absolute; top: 14px; right: 14px; width: 30px; height: 30px;
  border-radius: 10px; display: grid; place-items: center; pointer-events: none; z-index: 1; }
.dash-tile-ic.ic svg.i { width: 17px; height: 17px; }
.dash .dash-tiles .tile .value { font-size: 26px; }
.dash .dash-tiles { padding: 4px 8px 8px; gap: 10px; }
.dash .dash-tiles .tile { background: color-mix(in srgb, var(--on-surface) 3.5%, transparent); box-shadow: none; border-color: transparent; border-radius: 18px; }
.dash-tile .tile .label { padding-right: 34px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
@media (max-width: 1080px) {
  .dash-grid { grid-template-columns: minmax(0, 1fr); }
  .dash-side { order: -1; }
}
@media (max-width: 1080px) { .dash-figures { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@media (max-width: 599px) {
  .dash-figures { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 10px; }
  .dash-figures .tile { padding: 14px; }
  .dash .tile .value { font-size: 29px; }
  .dash-tile .delta .delta-vs { display: none; }
  .dash .page-head .btn.text { display: none; }
  .dash .rows .row { flex-wrap: nowrap; }
  .dash .rows .row .body { flex: 1 1 0; min-width: 0; }
  .dash .rows .row .trailing { flex: none; width: auto; margin: 0; }
  .dash .rows .row .trailing > svg.i { display: none; }
  .dash .rows .row .title, .dash .rows .row .detail { white-space: normal; }
  .dash-head { flex-wrap: wrap; gap: 0 12px; }
    .dash .page-head { position: static; background: none; -webkit-mask: none; mask: none; gap: 14px; padding: 20px calc(var(--gutter, 16px) + 2px) 14px; }
  .dash .page-head h1 { font-size: 27px; }
  .dash .page-head .actions { display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); width: 100%; margin: 0; }
  .dash .page-head .btn { height: 46px; justify-content: center; }
  .dash-card { border-radius: 22px; }
  .dash-note { flex-basis: 100%; margin: 0; padding: 0; text-align: left; }
  .dash .dash-tiles { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .dash-tiles .tile .label { white-space: normal; }
}
.dash-rows a.body { text-decoration: none; color: inherit; }
.dash-rows a.body:hover .title { text-decoration: underline; }
.dash .delta .up { font-weight: 600; color: var(--green-fg); }
.dash .delta .down { font-weight: 600; color: var(--on-surface); }

.tool-finder { position: relative; display: flex; align-items: center; gap: 12px; height: 56px; margin-top: 18px;
  padding: 0 18px 0 20px; border-radius: 999px; background: var(--glass-strong);
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge);
  -webkit-backdrop-filter: var(--glass-blur); backdrop-filter: var(--glass-blur);
  transition: border-color .15s, box-shadow .15s; }
.tool-finder:focus-within { border-color: var(--primary);
  box-shadow: 0 0 0 1px var(--primary), var(--glass-shadow-lift), inset 0 1px 0 var(--glass-edge); }
.tool-finder-ic { display: grid; place-items: center; color: var(--on-surface-variant); }
.tool-finder-ic svg { width: 22px; height: 22px; }
.tool-finder input { all: unset; flex: 1; min-width: 0; font: inherit; font-size: 16px; color: var(--on-surface); }
.tool-finder input::placeholder { color: var(--on-surface-variant); opacity: .85; }
.tool-finder input::-webkit-search-cancel-button { cursor: pointer; }
.tool-finder { margin: 0 0 16px; }
.tool-nav { --app: #4c6ef5; flex: none; display: flex; align-items: stretch; min-height: 58px; margin: 14px 0 6px;
  padding: 0 18px 0 8px; border-radius: 29px; background: var(--glass);
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.tool-nav[data-tint=teal] { --app: #1d9a9a; }
.tool-nav[data-tint=green] { --app: #2f9e5b; }
.tool-nav[data-tint=red] { --app: #d9534a; }
.tool-nav[data-tint=purple] { --app: #7c5cdb; }
.tool-nav[data-tint=pink] { --app: #d6487e; }
.tool-nav[data-tint=amber] { --app: #d9851c; }
.tool-nav-id { display: flex; align-items: center; flex: none; min-width: 0; }
.tool-nav-all { display: inline-flex; align-items: center; gap: 2px; flex: none; height: 34px; padding: 0 12px 0 5px;
  border-radius: 999px; font-size: 13px; font-weight: 500; color: var(--on-surface-variant); text-decoration: none; }
.tool-nav-all svg.i { width: 19px; height: 19px; transform: rotate(180deg); }
.tool-nav-all:hover { background: color-mix(in srgb, var(--on-surface) 8%, transparent); color: var(--on-surface); }
.tool-nav-name { display: flex; align-items: center; gap: 10px; min-width: 0; padding: 0 20px 0 10px; color: var(--on-surface); text-decoration: none; }
.tool-nav-name .ic { flex: none; width: 32px; height: 32px; border-radius: 10px; }
.tool-nav-name .ic svg.i { width: 18px; height: 18px; }
.tool-nav-name b { font-size: 15px; font-weight: 650; letter-spacing: -.1px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.tool-nav-items { flex: 1; min-width: 0; display: flex; align-items: stretch; gap: 2px; padding-left: 10px;
  overflow-x: auto; scrollbar-width: none; position: relative; }
.tool-nav-items::-webkit-scrollbar { display: none; }
.tool-nav-items::before { content: ""; position: sticky; left: 0; flex: none; align-self: center; width: 1px; height: 22px; margin-right: 8px;
  background: color-mix(in srgb, var(--on-surface) 16%, transparent); }
.tool-nav-item { position: relative; display: inline-flex; align-items: center; gap: 7px; flex: none; padding: 0 12px;
  font-size: 13.8px; font-weight: 500; color: var(--on-surface-variant); text-decoration: none; white-space: nowrap;
  transition: color .16s var(--ease); }
.tool-nav-item::after { content: ""; position: absolute; left: 12px; right: 12px; bottom: 0; height: 3px; border-radius: 3px 3px 0 0;
  background: var(--app); transform: scaleX(0); transition: transform .22s var(--ease); }
.tool-nav-item:hover { color: var(--on-surface); }
.tool-nav-item.on { color: var(--on-surface); font-weight: 650; }
.tool-nav-item.on::after { transform: none; }
/* The bar over one site, as over an app in the CMS: whose it is, a way to
   open it, and its sections with their icons. */
.app-nav { --app: #4c6ef5; flex: none; margin: 0 0 14px; border-radius: 20px; background: var(--glass-strong);
  border: 1px solid var(--glass-stroke); box-shadow: var(--glass-shadow), inset 0 1px 0 var(--glass-edge); }
.app-nav[data-tint=teal] { --app: #1d9a9a; }
.app-nav[data-tint=green] { --app: #2f9e5b; }
.app-nav[data-tint=red] { --app: #d9534a; }
.app-nav[data-tint=purple] { --app: #7c5cdb; }
.app-nav[data-tint=pink] { --app: #d6487e; }
.app-nav[data-tint=amber] { --app: #d9851c; }
.app-nav-top { display: flex; align-items: center; gap: 6px; padding: 10px 14px 10px 10px; border-radius: 20px 20px 0 0;
  border-bottom: 1px solid var(--outline-variant);
  background: linear-gradient(90deg, color-mix(in srgb, var(--app) 13%, transparent), transparent 55%); }
.app-nav-name { display: flex; align-items: center; gap: 11px; min-width: 0; margin-right: auto; color: var(--on-surface); text-decoration: none; }
.app-nav-name b { font-size: 15.5px; font-weight: 650; letter-spacing: -.1px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.app-nav-name .ic { flex: none; width: 34px; height: 34px; border-radius: 11px; background: var(--app); color: #fff; }
.app-nav-name .ic svg.i { width: 19px; height: 19px; }
.app-nav-visit { display: inline-flex; align-items: center; gap: 7px; flex: none; padding: 6px 12px; border-radius: 999px;
  font-size: 13px; font-weight: 500; color: var(--on-surface-variant); text-decoration: none; }
.app-nav-visit:hover { background: color-mix(in srgb, var(--on-surface) 7%, transparent); color: var(--on-surface); }
.app-nav-visit i { width: 8px; height: 8px; border-radius: 50%; background: #2E9D5B; box-shadow: 0 0 0 3px color-mix(in srgb, #2E9D5B 22%, transparent); }
.app-nav-visit.off i { background: var(--outline); box-shadow: none; }
.app-nav-visit svg.i { width: 14px; height: 14px; }
.app-nav-items { display: flex; flex-wrap: wrap; gap: 4px; padding: 8px; }
.app-nav-item { display: inline-flex; align-items: center; gap: 8px; height: 38px; padding: 0 13px 0 11px; border-radius: 12px;
  font-size: 13.5px; font-weight: 500; color: var(--on-surface-variant); text-decoration: none; white-space: nowrap;
  transition: background .16s var(--ease), color .16s var(--ease); }
.app-nav-item svg.i { width: 18px; height: 18px; flex: none; opacity: .85; }
.app-nav-item:hover { background: color-mix(in srgb, var(--on-surface) 7%, transparent); color: var(--on-surface); }
.app-nav-item.on { background: color-mix(in srgb, var(--app) 16%, transparent); color: color-mix(in srgb, var(--app) 72%, var(--on-surface)); font-weight: 650; }
html.dark .app-nav-item.on { background: color-mix(in srgb, var(--app) 34%, transparent); color: color-mix(in srgb, var(--app) 35%, #fff); }
@media (prefers-color-scheme: dark) { html.system .app-nav-item.on { background: color-mix(in srgb, var(--app) 34%, transparent); color: color-mix(in srgb, var(--app) 35%, #fff); } }
.app-nav-item.on svg.i { opacity: 1; }
.app-nav-item:focus-visible, .app-nav-all:focus-visible, .app-nav-name:focus-visible, .app-nav-visit:focus-visible {
  outline: 2px solid var(--primary); outline-offset: 1px; border-radius: 12px; }
.app-nav-badge { min-width: 20px; height: 20px; padding: 0 6px; border-radius: 999px; display: inline-grid; place-items: center;
  background: var(--app); color: #fff; font-size: 11.5px; font-weight: 650; font-variant-numeric: tabular-nums; }
@media (max-width: 720px) {
  .app-nav-items { position: relative; flex-wrap: nowrap; overflow-x: auto; scrollbar-width: none; }
  .app-nav-items::-webkit-scrollbar { display: none; }
  .app-nav-visit { font-size: 0; gap: 0; padding: 8px; }
}
.app-nav-all { display: inline-flex; align-items: center; gap: 2px; flex: none; height: 34px; padding: 0 12px 0 5px;
  border-radius: 999px; font-size: 13px; font-weight: 500; color: var(--on-surface-variant); text-decoration: none; }
.app-nav-all svg.i { width: 19px; height: 19px; transform: rotate(180deg); }
.app-nav-all:hover { background: color-mix(in srgb, var(--on-surface) 8%, transparent); color: var(--on-surface); }
.content > .app-nav:first-child { margin-top: 12px; }
.tool-nav { margin: 0 0 14px; }
.content > .tool-nav:first-child { margin-top: 12px; }
.tool-nav-item:focus-visible, .tool-nav-all:focus-visible, .tool-nav-name:focus-visible { outline: 2px solid var(--primary); outline-offset: -3px; border-radius: 12px; }
/* on a section itself the bar is the way back */
.content:has(> .tool-nav.at) .page-head > a.icon-btn:first-child { display: none; }
.set-nav .tool-nav-item { align-self: center; height: 36px; padding: 0 13px; border-radius: 999px; }
.set-nav .tool-nav-item::after { display: none; }
.set-nav .tool-nav-item:hover { background: color-mix(in srgb, var(--on-surface) 6%, transparent); }
.set-nav .tool-nav-item.on { background: var(--secondary-container); color: var(--on-secondary-container); }
@media (max-width: 1180px) {
  .tool-nav { flex-wrap: wrap; border-radius: 22px; padding: 0 10px; }
  .tool-nav-id { flex: 1 1 100%; height: 52px; }
  .tool-nav-items { flex: 1 1 100%; height: 42px; padding-left: 0; }
  .tool-nav-items::before { display: none; }
}
.tool-grid.four { grid-template-columns: repeat(4, minmax(0, 1fr)); margin-bottom: 26px; }
@media (max-width: 1100px) { .tool-grid.four { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
.trail { list-style: none; display: flex; flex-wrap: wrap; gap: 8px 26px; margin: 0 4px 20px; padding: 0; font-size: 14px; color: var(--on-surface-variant); }
.trail li, .trail a { display: inline-flex; align-items: center; gap: 9px; color: inherit; text-decoration: none; }
.trail i { display: inline-grid; place-items: center; width: 24px; height: 24px; border-radius: 50%; font-style: normal; font-size: 12.5px; font-weight: 600; background: var(--sc-high); }
.trail i svg { width: 15px; height: 15px; }
.trail .on { color: var(--on-surface); font-weight: 600; }
.trail .on i { background: var(--primary); color: var(--on-primary); }
.trail .done i { background: var(--green-bg); color: var(--green-fg); }
.trail a:hover { color: var(--primary); }
.picked { display: flex; gap: 20px; align-items: center; padding-bottom: 16px; }
.picked .shot { flex: none; width: 190px; aspect-ratio: 16 / 10; border-radius: 14px; overflow: hidden; background: var(--sc-high); }
.picked .shot img { display: block; width: 100%; height: 100%; object-fit: cover; object-position: top; }
.picked + .rows { margin: 0 -20px -20px; border-top: 1px solid var(--outline-variant); }
.login { margin: 4px 0 20px; border: 1px solid var(--outline-variant); border-radius: 16px; }
.login > summary { display: flex; gap: 12px; align-items: center; padding: 13px 16px; cursor: pointer; list-style: none; }
.login > summary::-webkit-details-marker { display: none; }
.login > summary svg { flex: none; width: 20px; height: 20px; color: var(--on-surface-variant); transition: transform .2s var(--ease); }
.login[open] > summary svg { transform: rotate(90deg); }
.login > summary b { display: block; font-weight: 600; font-size: 14.5px; }
.login > summary b + span { font-size: 13px; color: var(--on-surface-variant); }
.login > div { padding: 6px 16px 4px; }
.section-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
.section-row .btn { margin-top: 14px; }
@media (max-width: 639px) { .picked { flex-direction: column; align-items: flex-start; } }
form.inline:has(.selbox) { display: inline-flex; align-items: center; gap: 6px; }
.hint + .btn { margin-top: 16px; }
.banner .msg p + form { margin-top: 8px; }
.states .row { flex-wrap: nowrap; }
.rows.states .row + .row::before { left: 20px; }
@media (max-width: 639px) { table.tbl td.wrap { min-width: 170px; } .states .row { align-items: center; } .states .row .body { flex: 1 1 auto; } .states .row .trailing { flex: none; width: auto; margin: 0; } }
.flat.wrap { overflow-wrap: anywhere; }
.crumb { margin: 0 0 4px; font-size: 14px; }
.crumb a { color: var(--primary); }
@media (max-width: 639px) { .card-in { padding: 16px; } .log-do { margin-left: 0; } }

@media (prefers-reduced-transparency: reduce) {
  .shell, .rail, .auth { --glass-blur: none; }
  .shell, .auth { --glass: var(--sc-lowest); --glass-strong: var(--sc-lowest); }
  .shell::before { display: none; }
  .rail .theme-menu .pop { background: var(--sc); }
}
"#;

/// The stylesheet, inlined.
///
/// One request, no build step, no cache-busting to get wrong. Built once and
/// cached because the dark tokens are emitted twice — for the `dark` class and
/// again inside a `prefers-color-scheme` query for `system`.
pub fn style() -> &'static str {
    static STYLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STYLE.get_or_init(|| {
        format!(
            "{BASE}{charts}\nhtml.dark, .rail {{{DARK}}}\n@media (prefers-color-scheme: dark) {{ html.system {{{DARK}}} }}\n",
            charts = crate::charts::STYLE,
        )
    })
}

// ---------------------------------------------------------------------------
// The page shell
// ---------------------------------------------------------------------------

/// A navigation entry in the rail.
pub struct NavItem {
    pub label: &'static str,
    pub href: String,
    /// A key from [`icon`].
    pub icon: &'static str,
    /// One of the `tint-*` classes.
    pub tint: &'static str,
    pub active: bool,
    /// Opens in a new tab — for "View site" and the like.
    pub external: bool,
    /// Something new is waiting there.
    pub new: i64,
}

impl NavItem {
    pub fn new(label: &'static str, href: impl Into<String>, icon: &'static str, tint: &'static str, active: bool) -> Self {
        Self { label, href: href.into(), icon, tint, active, external: false, new: 0 }
    }

    pub fn waiting(mut self, n: i64) -> Self {
        self.new = n;
        self
    }

    pub fn external(mut self) -> Self {
        self.external = true;
        self
    }
}

/// The signed-in identity shown in the rail's foot.
pub struct Who {
    pub name: String,
    pub detail: String,
    /// Where the block links, if anywhere.
    pub href: Option<String>,
    /// Where the sign-out button posts to.
    pub signout: String,
}

/// Everything a full page needs.
///
/// A struct rather than nine positional arguments: the panels differ in a
/// handful of these and a mis-ordered pair of `&str`s is not a compile error.
pub struct Page<'a> {
    pub title: &'a str,
    pub platform: &'a str,
    /// What distinguishes the two panels at a glance. The operator console says
    /// so in its rail, because an operator with both open needs to know which
    /// one they are about to click Suspend in.
    pub tag: Option<&'a str>,
    pub brand_href: &'a str,
    /// Where the field under the logo searches, in the dashboards.
    pub search: Option<&'a str>,
    pub nav: &'a [NavItem],
    pub who: Option<&'a Who>,
    pub flash: Option<&'a Flash>,
    pub theme: Theme,
    pub body: &'a str,
}

impl<'a> Page<'a> {
    pub fn new(title: &'a str, platform: &'a str, theme: Theme, body: &'a str) -> Self {
        Self {
            title,
            platform,
            tag: None,
            brand_href: "/",
            search: None,
            nav: &[],
            who: None,
            flash: None,
            theme,
            body,
        }
    }
}

/// The platform's own mark: the vuuut-click logo — the italic serif `v` on a
/// tile with the bottom-left corner squared off and a north-east arrow riding
/// its top-right. One glyph across the dashboard and the console; the rail's
/// sub-label is what says which panel you are in.
const BRAND_GLYPH: &str = "v<span>↗</span>";

/// The mark of a link to the page being shown.
fn here(href: &str) -> &'static str {
    if crate::modules::path() == href { r#" aria-current="page""# } else { "" }
}

/// The brand lockup: the platform's tile, its name, and the panel tag.
fn brand(platform: &str, tag: Option<&str>, href: &str) -> String {
    format!(
        r#"<a class="brand" href="{href}"{here}><span class="brand-mark" aria-hidden="true">{mark}</span>
<span class="brand-name"><b>{platform}</b>{tag}</span></a>"#,
        href = attr(href),
        here = here(href),
        mark = BRAND_GLYPH,
        platform = esc(platform),
        // Every panel wears a sub-label under the wordmark, the way the Click
        // dashboard reads "vuuut / CLICK"; the customer panels say which
        // product this is.
        tag = format!(r#"<span class="tag">{}</span>"#, esc(tag.unwrap_or("Pro"))),
    )
}

/// The appearance menu: Dark, Light, System, each a one-button form.
///
/// `next` is where the browser comes back to, so the choice does not cost the
/// page you were reading. It is a path from this application, never anything a
/// visitor supplied — see `crate::public::appearance`, which validates it
/// again on the way in.
fn appearance(current: Theme, next: &str) -> String {
    let options: String = [
        (Theme::Dark, "Dark", "moon"),
        (Theme::Light, "Light", "sun"),
        (Theme::System, "System", "monitor"),
    ]
    .iter()
    .map(|(value, label, glyph)| {
        format!(
            r#"<form method="post" action="/appearance">
<input type="hidden" name="theme" value="{value}">
<input type="hidden" name="next" value="{next}">
<button type="submit" class="menu-item{on}">{glyph} {label}<span class="ck">{check}</span></button>
</form>"#,
            value = value.as_str(),
            next = attr(next),
            on = if *value == current { " on" } else { "" },
            glyph = svg_stroke(glyph),
            label = label,
            check = svg("check"),
        )
    })
    .collect();

    format!(
        r#"<details class="theme-menu">
<summary class="icon-btn" title="Appearance" aria-label="Appearance">{sun}{moon}</summary>
<div class="pop"><p class="pop-title">Appearance</p>{options}</div>
</details>"#,
        sun = svg_stroke("sun"),
        moon = svg_stroke("moon"),
        options = options,
    )
}

/// The search under the logo. Where the rail is only icons wide the field is
/// hidden and the button alone opens the search page.
fn rail_search(action: &str) -> String {
    format!(
        r#"<form method="get" action="{action}" class="rail-search" role="search"><button type="submit" title="Search" aria-label="Search">{glyph}</button>
<input type="search" name="q" placeholder="Search" aria-label="Search the dashboard" autocomplete="off"></form>"#,
        action = attr(action),
        glyph = svg("search"),
    )
}

/// The side navigation.
fn rail(page: &Page) -> String {
    let links: String = page
        .nav
        .iter()
        .map(|item| {
            format!(
                r#"<a class="nav-item{cls}" href="{href}"{current}{target}><span class="ic tint-{tint}">{svg}</span><span class="nav-label">{label}</span>{new}</a>"#,
                new = if item.new > 0 { format!(r#"<span class="seg-count" title="New">{}</span>"#, item.new) } else { String::new() },
                cls = if item.active { " active" } else { "" },
                current = if item.active { r#" aria-current="page""# } else { "" },
                href = attr(&item.href),
                target = if item.external { r#" target="_blank" rel="noopener""# } else { "" },
                tint = item.tint,
                svg = svg(item.icon),
                label = esc(item.label),
            )
        })
        .collect();

    // The appearance menu comes back to the page it was opened from; with no
    // rail-bearing page that is unknowable, so the brand's own href stands in.
    let foot = match page.who {
        Some(who) => {
            let initial = who
                .name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".into());
            let inner = format!(
                r#"<span class="avatar">{initial}</span><div><b>{name}</b><span>{detail}</span></div>"#,
                initial = esc(&initial),
                name = esc(&who.name),
                detail = esc(&who.detail),
            );
            // The rail is narrow enough that a full name or address is usually
            // ellipsed, so the tooltip carries them rather than restating what
            // the link obviously is.
            let block = match &who.href {
                Some(href) => format!(
                    r#"<a class="who-link" href="{href}"{here} aria-label="Account for {name}" title="{name} · {detail}">{inner}</a>"#,
                    href = attr(href),
                    here = here(href),
                    name = attr(&who.name),
                    detail = attr(&who.detail),
                    inner = inner,
                ),
                None => format!(r#"<div class="who-link">{inner}</div>"#),
            };
            format!(
                r#"<div class="rail-foot"><div class="who">{block}
{appearance}
<form method="post" action="{signout}" class="inline">
<button class="icon-btn" type="submit" title="Sign out" aria-label="Sign out">{logout}</button></form>
</div></div>"#,
                block = block,
                appearance = appearance(page.theme, page.brand_href),
                signout = attr(&who.signout),
                logout = svg("logout"),
            )
        }
        None => format!(
            r#"<div class="rail-foot"><div class="who">{appearance}</div></div>"#,
            appearance = appearance(page.theme, page.brand_href)
        ),
    };

    format!(
        r#"<aside class="rail">{brand}{search}<nav class="nav-scroll" aria-label="Dashboard navigation">{links}</nav>{foot}</aside>"#,
        brand = brand(page.platform, page.tag, page.brand_href),
        search = page.search.map(rail_search).unwrap_or_default(),
        links = links,
        foot = foot,
    )
}

/// The document around a body.
fn document(title: &str, platform: &str, theme: Theme, inner: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="en"{class} data-theme="{theme}"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · {platform}</title>
<meta name="robots" content="noindex">
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 48 48'%3E%3Cpath d='M14 0H34A14 14 0 0 1 48 14V34A14 14 0 0 1 34 48H4A4 4 0 0 1 0 44V14A14 14 0 0 1 14 0Z' fill='%23984059'/%3E%3Ctext x='22' y='33' font-family='Georgia,serif' font-style='italic' font-size='30' fill='%23fff' text-anchor='middle'%3Ev%3C/text%3E%3Cpath d='M31 17 40 8M32 8H40V16' stroke='%23fff' stroke-width='2.5' fill='none' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Outfit:wght@400;500;600;700&amp;family=Fraunces:opsz,wght@9..144,500..700&amp;family=Roboto+Mono:wght@400;500&amp;display=swap">
<style>{style}</style>
</head><body>{inner}</body></html>"#,
        class = theme.html_class(),
        theme = theme.as_str(),
        title = esc(title),
        platform = esc(platform),
        style = style(),
        inner = inner,
    )
}

/// A page with the navigation rail.
pub fn page(p: Page) -> String {
    let inner = format!(
        r#"<div class="shell">{rail}<main class="main"><div class="content">{flash}{body}</div></main></div>"#,
        rail = rail(&p),
        flash = p.flash.map(flash_banner).unwrap_or_default(),
        body = p.body,
    );
    document(p.title, p.platform, p.theme, &inner)
}

/// A page with a top bar instead of a rail — the public, signed-out pages.
pub fn public_page(p: Page) -> String {
    let nav: String = p
        .nav
        .iter()
        .map(|item| {
            format!(
                r#"<a href="{href}"{cls}>{label}</a>"#,
                href = attr(&item.href),
                // The last entry on a marketing page is the call to action;
                // `active` is what a caller sets to say so.
                cls = if item.active { r#" class="cta""# } else { "" },
                label = esc(item.label),
            )
        })
        .collect();

    let inner = format!(
        r#"<header class="topbar">{brand}<nav>{nav}</nav>{appearance}</header>
<main class="main"><div class="content">{flash}{body}</div></main>"#,
        brand = brand(p.platform, p.tag, p.brand_href),
        nav = nav,
        appearance = appearance(p.theme, p.brand_href),
        flash = p.flash.map(flash_banner).unwrap_or_default(),
        body = p.body,
    );
    document(p.title, p.platform, p.theme, &inner)
}

/// A centred, chrome-free page: sign-in, sign-up, reset, and the error pages.
///
/// `heading` and `sub` sit above the card, as Vuuut's own auth screens do;
/// `body` is the card's contents.
///
/// Chrome-free does not mean appearance-free: these are the pages a signed-out
/// visitor spends the longest on, so the switcher rides in the top corner. It
/// posts no `next` of its own — `crate::public::appearance` reads the page to
/// come back to off the `Referer`, which is what keeps a half-typed sign-in
/// form on screen when somebody flips to dark.
pub fn auth_page(
    title: &str,
    platform: &str,
    theme: Theme,
    heading: &str,
    sub: &str,
    flash: Option<&Flash>,
    card: &str,
    foot: &str,
) -> String {
    let inner = format!(
        r#"<div class="auth">
<span class="blob b1"></span><span class="blob b2"></span><span class="blob b3"></span>
<div class="auth-top">{appearance}</div>
<div class="auth-box">
<div class="auth-logo" aria-hidden="true">{mark}</div>
<h1>{heading}</h1>
<p class="sub">{sub}</p>
{flash}
<div class="card padded">{card}</div>
{foot}
</div></div>"#,
        appearance = appearance(theme, ""),
        mark = BRAND_GLYPH,
        heading = esc(heading),
        sub = esc(sub),
        flash = flash.map(flash_banner).unwrap_or_default(),
        card = card,
        foot = foot,
    );
    document(title, platform, theme, &inner)
}

// ---------------------------------------------------------------------------
// Flash messages
// ---------------------------------------------------------------------------

/// A message carried across a redirect.
///
/// In the query string rather than a cookie: these are short, never secret,
/// and a cookie-based flash needs either a session for anonymous visitors or
/// server-side storage, both of which are more machinery than a sentence
/// deserves. The text is always escaped on the way out, and the kind is the
/// only other thing a URL can influence.
pub struct Flash {
    pub message: String,
    pub kind: FlashKind,
}

/// Three outcomes, because two were not enough.
///
/// [`FlashKind::Warn`] is for an action that *did* what was asked and still
/// left something wrong — saving an SMTP configuration that cannot send is the
/// case it exists for. Reporting that as success is how an operator comes to
/// believe mail works; reporting it as an error claims nothing was saved, and
/// invites them to submit the form again.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FlashKind {
    Ok,
    Warn,
    Err,
}

impl Flash {
    pub fn ok(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: FlashKind::Ok }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: FlashKind::Err }
    }
    /// Saved, but not working yet — and the message says which.
    pub fn warn(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: FlashKind::Warn }
    }

    /// Whether this reports success. Warnings do not: something was saved, but
    /// the operator still has a thing to fix.
    pub fn is_ok(&self) -> bool {
        self.kind == FlashKind::Ok
    }

    /// Read a flash out of `?ok=…` / `?warn=…` / `?err=…`.
    pub fn from_query(query: &std::collections::HashMap<String, String>) -> Option<Self> {
        if let Some(m) = query.get("ok") {
            return Some(Flash::ok(m.clone()));
        }
        if let Some(m) = query.get("warn") {
            return Some(Flash::warn(m.clone()));
        }
        query.get("err").map(|m| Flash::err(m.clone()))
    }

    /// Append this flash to a redirect target.
    pub fn to_query(&self) -> String {
        let key = match self.kind {
            FlashKind::Ok => "ok",
            FlashKind::Warn => "warn",
            FlashKind::Err => "err",
        };
        format!("{key}={}", urlencode(&self.message))
    }
}

fn flash_banner(flash: &Flash) -> String {
    banner(
        match flash.kind {
            FlashKind::Ok => BannerKind::Ok,
            FlashKind::Warn => BannerKind::Warn,
            FlashKind::Err => BannerKind::Error,
        },
        &esc(&flash.message),
    )
}

/// What a banner is saying.
#[derive(Clone, Copy)]
pub enum BannerKind {
    Ok,
    Error,
    Warn,
    Info,
}

/// A banner. `message` is **already escaped** — banners carry links often
/// enough that escaping here would make half of them unusable, so the call
/// site escapes its own values.
pub fn banner(kind: BannerKind, message: &str) -> String {
    let (class, glyph) = match kind {
        BannerKind::Ok => ("ok", "check"),
        BannerKind::Error => ("error", "warn"),
        BannerKind::Warn => ("warn", "warn"),
        BannerKind::Info => ("info", "info"),
    };
    format!(
        r#"<div class="banner {class}">{glyph}<div class="msg">{message}</div></div>"#,
        glyph = svg(glyph),
    )
}

// ---------------------------------------------------------------------------
// Chips
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum PillKind {
    Ok,
    Warn,
    Bad,
    Idle,
    Plain,
}

/// A status chip, coloured by meaning.
pub fn status_pill(label: &str, kind: PillKind) -> String {
    let class = match kind {
        PillKind::Ok => "chip ok",
        PillKind::Warn => "chip warn",
        PillKind::Bad => "chip bad",
        PillKind::Idle => "chip idle",
        PillKind::Plain => "chip",
    };
    format!(r#"<span class="{class}">{}</span>"#, esc(label))
}

/// The chip for a tenant's lifecycle state.
pub fn tenant_pill(status: pro_core::TenantStatus) -> String {
    use pro_core::TenantStatus as S;
    let kind = match status {
        S::Active => PillKind::Ok,
        S::Provisioning => PillKind::Warn,
        S::Suspended => PillKind::Bad,
        S::PendingDeletion => PillKind::Warn,
        S::Failed => PillKind::Bad,
        S::Deleted => PillKind::Idle,
    };
    status_pill(status.label(), kind)
}

/// The chip for a domain's verification state.
pub fn domain_pill(status: pro_core::DomainStatus) -> String {
    use pro_core::DomainStatus as D;
    let kind = match status {
        D::Active => PillKind::Ok,
        D::Verified => PillKind::Warn,
        D::Pending => PillKind::Warn,
        D::Failed => PillKind::Bad,
    };
    status_pill(status.label(), kind)
}

/// The chip for a domain on a site that is not serving the public.
///
/// A domain's own state and whether the site answers are two different
/// questions, and the address table is where a customer looks for the second
/// one. On a suspended site every address is shut regardless of how healthy
/// its DNS is, so saying so once — in place of the domain's state — is more
/// use than a green chip that has to be read together with a banner further
/// up the page.
///
/// A domain that has not resolved yet keeps its own label: "Waiting for DNS"
/// is still the thing its owner has to act on, and it stays true whether the
/// site is open or closed.
pub fn domain_pill_closed(status: pro_core::DomainStatus) -> String {
    use pro_core::DomainStatus as D;
    match status {
        D::Active | D::Verified => status_pill("Not serving", PillKind::Idle),
        other => domain_pill(other),
    }
}

// ---------------------------------------------------------------------------
// Page furniture
// ---------------------------------------------------------------------------

/// The sticky per-page app bar. `sub` and `actions` are **already escaped** —
/// both routinely carry links and chips.
pub fn page_head(title: &str, sub: &str, actions: &str) -> String {
    format!(
        r#"<div class="page-head editorial"><div class="heading"><h1>{title}</h1>{sub}</div>
{actions}</div>"#,
        title = esc(title),
        sub = if sub.is_empty() {
            String::new()
        } else {
            format!(r#"<p class="sub">{sub}</p>"#)
        },
        actions = if actions.is_empty() {
            String::new()
        } else {
            format!(r#"<div class="actions">{actions}</div>"#)
        },
    )
}

/// A group heading between cards.
pub fn section(title: &str) -> String {
    format!(r#"<p class="section">{}</p>"#, esc(title))
}

/// A card. `body` is trusted — it is assembled by these same functions.
pub fn card(body: &str) -> String {
    format!(r#"<div class="card padded">{body}</div>"#)
}

/// A card with no padding of its own, for a table or a list of rows.
pub fn card_flush(body: &str) -> String {
    format!(r#"<div class="card">{body}</div>"#)
}

/// One list row: a tinted leading icon, a title over a detail line, and
/// whatever trails it. `detail` and `trailing` are already escaped.
pub fn row(icon_name: &str, tint: &str, title: &str, detail: &str, trailing: &str) -> String {
    format!(
        r#"<div class="row"><span class="ic tint-{tint}">{icon}</span>
<div class="body"><span class="title">{title}</span><span class="detail">{detail}</span></div>
{trailing}</div>"#,
        tint = tint,
        icon = svg(icon_name),
        title = esc(title),
        detail = detail,
        trailing = if trailing.is_empty() {
            String::new()
        } else {
            format!(r#"<div class="trailing">{trailing}</div>"#)
        },
    )
}

/// A list of rows, in a card.
pub fn rows(body: &str) -> String {
    format!(r#"<div class="card"><div class="rows settings">{body}</div></div>"#)
}

/// A table, in a card. `head` cells may carry a `num`/`end` class by prefixing
/// the label with `num:` or `end:`; `body` is the already-rendered `<tr>`s.
pub fn table(head: &[&str], body: &str) -> String {
    let header: String = head
        .iter()
        .map(|label| {
            let (class, text) = match label.split_once(':') {
                Some((c, rest)) if c == "num" || c == "end" => (format!(r#" class="{c}""#), rest),
                _ => (String::new(), *label),
            };
            format!("<th{class}>{}</th>", esc(text))
        })
        .collect();
    format!(
        r#"<div class="card"><div class="tbl-wrap"><table class="tbl">
<thead><tr>{header}</tr></thead><tbody>{body}</tbody></table></div></div>"#
    )
}

/// The row a table shows when it has none of its own.
pub fn empty_row(columns: usize, message: &str) -> String {
    format!(
        r#"<tr><td class="empty-cell" colspan="{columns}">{}</td></tr>"#,
        esc(message)
    )
}

/// An empty-state block.
pub fn empty(heading: &str, body: &str, cta: Option<(&str, &str)>) -> String {
    let button = cta
        .map(|(label, href)| {
            format!(
                r#"<a class="btn" href="{}">{}{}</a>"#,
                attr(href),
                svg("add"),
                esc(label)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<div class="card"><div class="empty"><span class="ic">{glyph}</span>
<h2>{heading}</h2><p>{body}</p>{button}</div></div>"#,
        glyph = svg("vuuut"),
        heading = esc(heading),
        body = esc(body),
    )
}

/// A stat tile.
pub fn metric(label: &str, value: &str, note: Option<&str>) -> String {
    format!(
        r#"<div class="tile"><div class="label">{label}</div><div class="value">{value}</div>{note}</div>"#,
        label = esc(label),
        value = esc(value),
        note = note
            .map(|n| format!(r#"<div class="delta">{}</div>"#, esc(n)))
            .unwrap_or_default(),
    )
}

/// A usage meter. `used`/`limit`, with `None` meaning unlimited.
pub fn meter(label: &str, used: i64, limit: Option<i64>, render: fn(i64) -> String) -> String {
    let (value, bar) = match limit {
        Some(max) if max > 0 => {
            let pct = ((used as f64 / max as f64) * 100.0).clamp(0.0, 100.0);
            (
                format!("{} <span class=\"unit\">of {}</span>", render(used), render(max)),
                format!(
                    r#"<div class="bar{}"><span style="width:{pct:.0}%"></span></div>"#,
                    if pct >= 100.0 { " full" } else { "" }
                ),
            )
        }
        // A zero ceiling is a withheld feature, not a meter worth drawing.
        Some(_) => (
            format!("{} <span class=\"unit\">not included</span>", render(used)),
            String::new(),
        ),
        None => (
            format!("{} <span class=\"unit\">unlimited</span>", render(used)),
            String::new(),
        ),
    };
    format!(
        r#"<div class="tile"><div class="label">{}</div><div class="value">{}</div>{}</div>"#,
        esc(label),
        value,
        bar
    )
}

/// A plain number, with thousands separators.
pub fn number(n: i64) -> String {
    let negative = n < 0;
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if negative {
        format!("-{out}")
    } else {
        out
    }
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/// A `<form method=post>` wrapper.
///
/// Everything that changes state is a POST form rather than a link, so that
/// nothing destructive sits behind a URL a browser might prefetch or a crawler
/// might follow.
pub fn form(action: &str, body: &str) -> String {
    format!(r#"<form method="post" action="{}">{body}</form>"#, attr(action))
}

/// Fields side by side, each with its hint under it.
pub fn grid(fields: &[String]) -> String {
    format!(r#"<div class="grid2">{}</div>"#, fields.iter().map(|f| format!("<div>{f}</div>")).collect::<String>())
}

/// The same page for somebody who may only look at it: every form that would
/// change something is there, and switched off. The handlers refuse it as
/// well. A form marked `data-always` is about the reader, and stays.
pub fn freeze(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    while let Some(at) = rest.find("<form ") {
        let Some(open) = rest[at..].find('>').map(|n| at + n + 1) else { break };
        let tag = &rest[at..open];
        let Some(close) = rest[open..].find("</form>").map(|n| open + n) else { break };
        out.push_str(&rest[..open]);
        if tag.contains(r#"method="post""#) && !tag.contains("data-always") {
            out.push_str(&format!(r#"<fieldset class="frozen" disabled>{}</fieldset>"#, &rest[open..close]));
        } else {
            out.push_str(&rest[open..close]);
        }
        rest = &rest[close..];
    }
    out + rest
}

/// A one-button POST form, for an action with no other input.
///
/// `confirm` is `"Question|Explanation"`, and turns the button into the
/// `<details>` two-step described at the top of this module: no script, so it
/// still works under `default-src 'none'`.
pub fn action_button(action: &str, label: &str, class: &str, confirm: Option<&str>) -> String {
    let inner = match confirm {
        Some(text) => {
            let (question, explanation) = match text.split_once('|') {
                Some((q, e)) => (q, e),
                None => (text, "This cannot be undone."),
            };
            format!(
                r#"<details class="confirm"><summary class="btn {class}">{label}</summary>
<div class="pop"><p class="pop-title">{question}</p><p>{explanation}</p>
<div><button class="btn {class}" type="submit">{label}</button></div></div></details>"#,
                class = class,
                label = esc(label),
                question = esc(question),
                explanation = esc(explanation),
            )
        }
        None => format!(
            r#"<button class="btn {class}" type="submit">{}</button>"#,
            esc(label)
        ),
    };
    format!(
        r#"<form method="post" action="{}" class="inline">{inner}</form>"#,
        attr(action)
    )
}

/// An M3 outlined text field with a floating label.
///
/// The `placeholder=" "` is not decoration: it is what drives
/// `:placeholder-shown`, which is how the label knows whether to float.
pub fn field(
    name: &str,
    label: &str,
    kind: &str,
    value: &str,
    help: Option<&str>,
    required: bool,
) -> String {
    format!(
        r#"<label class="field" for="{id}">
<input type="{kind}" id="{id}" name="{name}" value="{value}" placeholder=" "{req}>
<span>{label}</span></label>{help}"#,
        id = attr(name),
        name = attr(name),
        kind = attr(kind),
        label = esc(label),
        value = attr(value),
        req = flag("required", required),
        help = help
            .map(|h| format!(r#"<p class="hint">{}</p>"#, esc(h)))
            .unwrap_or_default(),
    )
}

/// The same, with every attribute a caller might need.
pub fn field_full(
    name: &str,
    label: &str,
    kind: &str,
    value: &str,
    help: Option<&str>,
    extra: &str,
) -> String {
    format!(
        r#"<label class="field" for="{id}">
<input type="{kind}" id="{id}" name="{name}" value="{value}" placeholder=" "{extra}>
<span>{label}</span></label>{help}"#,
        id = attr(name),
        name = attr(name),
        kind = attr(kind),
        label = esc(label),
        value = attr(value),
        extra = extra,
        help = help
            .map(|h| format!(r#"<p class="hint">{}</p>"#, esc(h)))
            .unwrap_or_default(),
    )
}

/// Several lines of text, in the same outlined box.
pub fn area(name: &str, label: &str, value: &str, rows: usize, help: &str) -> String {
    format!(
        r#"<label class="field" for="{id}"><textarea id="{id}" name="{id}" rows="{rows}" placeholder=" " spellcheck="false">{value}</textarea>
<span>{label}</span></label><p class="hint">{help}</p>"#,
        id = attr(name),
        value = esc(value),
        label = esc(label),
        help = esc(help),
    )
}

/// A select, in the same outlined box. `options` is already-rendered
/// `<option>` markup.
pub fn select(
    name: &str,
    label: &str,
    options: &str,
    help: Option<&str>,
    disabled: bool,
) -> String {
    format!(
        r#"<label class="field fixed" for="{id}">
<select id="{id}" name="{name}"{dis}>{options}</select>
<span>{label}</span><span class="car">{car}</span></label>{help}"#,
        id = attr(name),
        name = attr(name),
        label = esc(label),
        options = options,
        dis = flag("disabled", disabled),
        car = svg("down"),
        help = help
            .map(|h| format!(r#"<p class="hint">{}</p>"#, esc(h)))
            .unwrap_or_default(),
    )
}

/// A compact select for a settings row's trailing slot — the value alone, with
/// the row's own text acting as its label.
pub fn selbox(name: &str, options: &str, disabled: bool, label: &str) -> String {
    format!(
        r#"<span class="selbox"><select name="{name}"{dis} aria-label="{label}">{options}</select>
<span class="car">{car}</span></span>"#,
        name = attr(name),
        dis = flag("disabled", disabled),
        label = attr(label),
        options = options,
        car = svg("down"),
    )
}

/// A radio button in a box, with the fields that belong to it: they are shown
/// while it is chosen.
pub fn choice_with(name: &str, value: &str, title: &str, about: &str, on: bool, under: &str) -> String {
    format!(
        r#"<div class="choice"><label><input type="radio" name="{}" value="{}"{}><span><b>{}</b><span>{}</span></span></label><div class="under">{under}</div></div>"#,
        attr(name), attr(value), flag("checked", on), esc(title), esc(about),
    )
}

/// An M3 switch.
pub fn switch(name: &str, on: bool, disabled: bool, label: &str) -> String {
    format!(
        r#"<label class="switch"><input type="checkbox" name="{name}" value="1"{on}{dis} aria-label="{label}">
<span class="track"><span class="thumb"></span></span></label>"#,
        name = attr(name),
        on = flag("checked", on),
        dis = flag("disabled", disabled),
        label = attr(label),
    )
}

/// The bar over one site or one customer, as over an app in the CMS.
pub struct AppNav<'a> {
    /// The list it is from: its name and address.
    pub back: (&'a str, &'a str),
    pub title: &'a str,
    pub icon: &'a str,
    pub tint: &'a str,
    pub home: &'a str,
    /// Where it can be seen: an address, or in a word why not.
    pub visit: Option<std::result::Result<&'a str, &'a str>>,
    /// Address, label, icon, and whether it is the one shown.
    pub items: Vec<(String, &'a str, &'a str, bool)>,
}

impl AppNav<'_> {
    pub fn show(&self) -> String {
        let links: String = self.items.iter().map(|(href, label, icon, on)| format!(
            r#"<a class="app-nav-item{}" href="{}"{}>{}<span>{label}</span></a>"#,
            if *on { " on" } else { "" }, attr(href), if *on { r#" aria-current="page""# } else { "" }, svg(icon),
        )).collect();
        let visit = match self.visit {
            Some(Ok(url)) => format!(r#"<a class="app-nav-visit" href="{}" target="_blank" rel="noopener" title="Open the site"><i></i>Open the site {}</a>"#, attr(url), svg("open")),
            Some(Err(why)) => format!(r#"<span class="app-nav-visit off"><i></i>{}</span>"#, esc(why)),
            None => String::new(),
        };
        format!(
            r#"<nav class="app-nav" data-tint="{tint}" aria-label="{title}"><div class="app-nav-top"><a class="app-nav-all" href="{at}">{chevron}{list}</a><a class="app-nav-name" href="{home}"><span class="ic">{icon}</span><b>{title}</b></a>{visit}</div><div class="app-nav-items">{links}</div></nav>"#,
            tint = self.tint, title = esc(self.title), at = attr(self.back.1), chevron = svg("chevron"), list = esc(self.back.0), home = attr(self.home), icon = svg(self.icon),
        )
    }
}

/// A row of filter links. Each item is `(href, label, count, active)`.
pub fn seg_bar(items: &[(String, String, Option<i64>, bool)]) -> String {
    let links: String = items
        .iter()
        .map(|(href, label, count, active)| {
            format!(
                r#"<a class="seg{on}" href="{href}">{label}{count}</a>"#,
                on = if *active { " on" } else { "" },
                href = attr(href),
                label = esc(label),
                count = count
                    .map(|n| format!(r#"<span class="seg-count">{}</span>"#, number(n)))
                    .unwrap_or_default(),
            )
        })
        .collect();
    format!(r#"<div class="seg-bar">{links}</div>"#)
}

/// A search bar that submits itself.
pub fn search_form(action: &str, value: &str, placeholder: &str) -> String {
    format!(
        r#"<form method="get" action="{action}" class="search" role="search">{glyph}
<input type="search" name="q" value="{value}" placeholder="{placeholder}" aria-label="{placeholder}">
<button class="btn tonal" type="submit">Search</button></form>"#,
        action = attr(action),
        glyph = svg("search"),
        value = attr(value),
        placeholder = attr(placeholder),
    )
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// Render a timestamp as something a person reads.
///
/// Relative for anything recent, because "3 minutes ago" is what a reader of
/// an operator console actually wants from a timestamp, and absolute beyond a
/// week where the exact date starts to matter more than the distance.
pub fn when(timestamp: Option<&str>) -> String {
    let Some(parsed) = timestamp.and_then(pro_core::parse_iso) else {
        return "—".into();
    };
    let delta = chrono::Utc::now().signed_duration_since(parsed);
    let secs = delta.num_seconds();
    if secs < 0 {
        // A future timestamp: a trial end or a scheduled deletion.
        let ahead = -secs;
        return match ahead {
            s if s < 3600 => format!("in {} min", (s / 60).max(1)),
            s if s < 86_400 => format!("in {} h", s / 3600),
            s if s < 172_800 => "in 1 day".into(),
            s => format!("in {} days", s / 86_400),
        };
    }
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 172_800 => "1 day ago".into(),
        s if s < 604_800 => format!("{} days ago", s / 86_400),
        _ => parsed.format("%-d %b %Y").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule the whole module rests on. A customer controls their site
    /// title; an operator reading the console must not be attackable by it.
    #[test]
    fn escapes_every_dangerous_character() {
        assert_eq!(
            esc("<script>alert('x')</script>"),
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"
        );
        assert_eq!(esc(r#"a"b"#), "a&quot;b");
        assert_eq!(esc("a&b"), "a&amp;b");
        // Ampersand first, or an escape would be double-escaped into a
        // literal `&amp;lt;`.
        assert_eq!(esc("&lt;"), "&amp;lt;");
        assert_eq!(esc("plain text"), "plain text");
        assert_eq!(esc(""), "");
    }

    /// A hostile site title must not break out of an attribute.
    #[test]
    fn attribute_injection_is_closed() {
        let hostile = r#"" onmouseover="steal()"#;
        let html = field("title", "Title", "text", hostile, None, false);
        assert!(!html.contains(r#"onmouseover="steal()"#), "got {html}");
        assert!(html.contains("&quot;"));
    }

    fn sample_page<'a>(body: &'a str, flash: Option<&'a Flash>, nav: &'a [NavItem]) -> Page<'a> {
        Page {
            title: "<title>",
            platform: "<platform>",
            tag: Some("<tag>"),
            brand_href: "/",
            search: None,
            nav,
            who: None,
            flash,
            theme: Theme::Light,
            body,
        }
    }

    /// A tenant name goes into a page unescaped nowhere.
    #[test]
    fn page_escapes_its_inputs() {
        let nav = [NavItem::new("Sites", "/x?a=1&b=2", "sites", "blue", true)];
        let flash = Flash::err("<bad>");
        let html = page(sample_page("<p>body passes through</p>", Some(&flash), &nav));
        // Both the page title and the platform name arrive escaped inside the
        // real <title> element, so a hostile value cannot close it and open a
        // tag of its own.
        assert!(
            html.contains("<title>&lt;title&gt; · &lt;platform&gt;</title>"),
            "got {html}"
        );
        assert!(html.contains("&lt;platform&gt;"));
        assert!(html.contains("&lt;tag&gt;"));
        assert!(html.contains("&lt;bad&gt;"));
        assert!(html.contains("/x?a=1&amp;b=2"));
        // The body is trusted: it is assembled by these same functions.
        assert!(html.contains("<p>body passes through</p>"));
    }

    /// The rail is what the Material 3 shell is, so a nav page must have one.
    #[test]
    fn a_nav_page_renders_the_rail() {
        let nav = [
            NavItem::new("Sites", "/dashboard", "sites", "blue", true),
            NavItem::new("Billing", "/dashboard/billing", "billing", "green", false),
        ];
        let html = page(sample_page("", None, &nav));
        assert!(html.contains(r#"<aside class="rail">"#));
        assert!(html.contains(r#"class="nav-item active""#));
        assert!(html.contains(r#"class="ic tint-blue""#));
        assert!(html.contains(r#"class="ic tint-green""#));
        // The appearance switcher is three forms, not a script.
        assert!(html.contains(r#"action="/appearance""#));
        assert!(!html.to_lowercase().contains("<script"));
    }

    /// Every page carries the M3 tokens and both colour schemes.
    #[test]
    fn the_stylesheet_carries_both_schemes() {
        let css = style();
        assert!(css.contains("--primary: #984059"), "the light scheme's accent");
        assert!(css.contains("html.dark"), "a forced dark choice");
        assert!(
            css.contains("prefers-color-scheme: dark") && css.contains("html.system"),
            "a `system` choice resolves in CSS, since the server cannot"
        );
        // Called twice, built once.
        assert!(std::ptr::eq(style(), style()));
    }

    #[test]
    fn themes_round_trip() {
        assert_eq!(Theme::parse("dark"), Some(Theme::Dark));
        assert_eq!(Theme::parse("system"), Some(Theme::System));
        assert_eq!(Theme::parse("light"), Some(Theme::Light));
        assert_eq!(Theme::parse("neon"), None);
        assert_eq!(Theme::default(), Theme::Light);
        // Light is the stylesheet's own :root, so it needs no class.
        assert_eq!(Theme::Light.html_class(), "");
        assert!(Theme::Dark.html_class().contains("dark"));
    }

    /// A dark page must render dark from the first paint — no light flash,
    /// which without script means the class has to be on `<html>` already.
    #[test]
    fn a_dark_choice_is_server_rendered() {
        let mut p = sample_page("", None, &[]);
        p.theme = Theme::Dark;
        let html = page(p);
        assert!(html.contains(r#"<html lang="en" class="dark" data-theme="dark">"#), "got {html}");
    }

    /// The switcher must be *on* every surface, not just the panels. A visitor
    /// who has not signed in only ever sees the public pages and the auth
    /// pages, so a control missing from those is a control they do not have.
    #[test]
    fn every_surface_carries_the_switcher() {
        let rail = page(sample_page("", None, &[]));
        let public = public_page(sample_page("", None, &[]));
        let centred = auth_page("Sign in", "Pro", Theme::Light, "Sign in", "", None, "", "");
        for (surface, html) in [("rail", &rail), ("public", &public), ("auth", &centred)] {
            assert!(
                html.contains(r#"<details class="theme-menu">"#),
                "the {surface} surface has no appearance switcher"
            );
            // All three choices, or it is not a switcher.
            for choice in [r#"value="dark""#, r#"value="light""#, r#"value="system""#] {
                assert!(html.contains(choice), "the {surface} switcher is missing {choice}");
            }
        }
    }

    /// The popover is `position: absolute`, so it needs a positioned ancestor.
    /// Without one it resolves against the initial containing block, and the
    /// rail's `bottom: 100%` then puts it off the top of the page — which is
    /// exactly how the public pages' switcher became unclickable. The anchor
    /// and the direction are both asserted, because either one alone is enough
    /// to lose the menu.
    #[test]
    fn the_popover_is_anchored_to_the_switcher_and_opens_into_the_page() {
        let css = style();

        // An anchor on the control itself, for every placement but the rail's.
        assert!(css.contains(".theme-menu { position: relative; }"), "no positioning context");
        // And downward, because every such placement sits at the top of the page.
        let default_pop = declarations(css, ".theme-menu .pop {");
        assert!(
            default_pop.contains("top: calc(100% + 10px)") && default_pop.contains("bottom: auto"),
            "the default popover must open downward, got: {default_pop}"
        );

        // The rail is the exception: it anchors to the foot row and opens
        // upward, out of the bottom of a tall column.
        assert!(css.contains(".rail .theme-menu { position: static; }"));
        let rail_pop = declarations(css, ".rail .theme-menu .pop {");
        assert!(
            rail_pop.contains("bottom: calc(100% + 10px)") && rail_pop.contains("top: auto"),
            "the rail popover must open upward, got: {rail_pop}"
        );
    }

    /// The declarations of the first rule with this selector. The stylesheet is
    /// a string constant, so this is enough of a parser to assert on one rule.
    fn declarations<'a>(css: &'a str, selector: &str) -> &'a str {
        css.split(selector)
            .nth(1)
            .unwrap_or_else(|| panic!("no rule for {selector}"))
            .split('}')
            .next()
            .unwrap()
    }

    /// A flash survives a redirect and is escaped on the way out.
    #[test]
    fn flashes_round_trip_through_a_query_string() {
        let f = Flash::ok("Site created & ready");
        let encoded = f.to_query();
        assert!(encoded.starts_with("ok="));
        assert!(!encoded.contains('&'), "the message must not break the query: {encoded}");

        let mut query = std::collections::HashMap::new();
        query.insert("err".to_string(), "<script>".to_string());
        let parsed = Flash::from_query(&query).unwrap();
        assert!(!parsed.is_ok());
        let html = page(sample_page("", Some(&parsed), &[]));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains(r#"class="banner error""#));
        assert!(!html.contains("<script>alert"));
    }

    #[test]
    fn ok_wins_when_both_are_present() {
        let mut query = std::collections::HashMap::new();
        query.insert("ok".to_string(), "done".to_string());
        query.insert("err".to_string(), "nope".to_string());
        assert!(Flash::from_query(&query).unwrap().is_ok());
        assert!(Flash::from_query(&std::collections::HashMap::new()).is_none());
    }

    /// A warning is saved-but-not-working: it round-trips as its own kind and
    /// draws as a warning, not as the success it is not.
    #[test]
    fn a_warning_flash_is_neither_success_nor_failure() {
        let f = Flash::warn("Settings saved. Mail is still not being sent.");
        assert!(f.to_query().starts_with("warn="));
        assert!(!f.is_ok());

        let mut query = std::collections::HashMap::new();
        query.insert("warn".to_string(), "Settings saved, but mail is off".to_string());
        let parsed = Flash::from_query(&query).unwrap();
        assert_eq!(parsed.kind, FlashKind::Warn);
        let html = page(sample_page("", Some(&parsed), &[]));
        assert!(html.contains(r#"class="banner warn""#), "got {html}");
        assert!(html.contains("but mail is off"));
    }

    #[test]
    fn meters_show_a_proportion() {
        let html = meter("Members", 250, Some(500), number);
        assert!(html.contains("250"));
        assert!(html.contains("of 500"));
        assert!(html.contains("width:50%"));
        assert!(!html.contains("bar full"));
    }

    /// A meter at or over its ceiling has to look different, because that is
    /// the moment the customer needs to notice it.
    #[test]
    fn a_full_meter_is_marked() {
        let at = meter("Members", 500, Some(500), number);
        assert!(at.contains("bar full"));
        // Over, which happens after a downgrade, must not overflow the bar.
        let over = meter("Members", 900, Some(500), number);
        assert!(over.contains("width:100%"));
        assert!(over.contains("bar full"));
    }

    #[test]
    fn unlimited_and_withheld_read_differently() {
        assert!(meter("Members", 10, None, number).contains("unlimited"));
        let withheld = meter("Newsletters", 0, Some(0), number);
        assert!(withheld.contains("not included"));
        assert!(!withheld.contains("<div class=\"bar"), "no bar to draw");
    }

    #[test]
    fn formats_thousands() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1_000), "1,000");
        assert_eq!(number(1_234_567), "1,234,567");
        assert_eq!(number(-4_200), "-4,200");
    }

    #[test]
    fn describes_times_relatively() {
        assert_eq!(when(None), "—");
        assert_eq!(when(Some("not a date")), "—");
        assert_eq!(when(Some(&pro_core::now_iso())), "just now");
        assert!(when(Some(&pro_core::days_from_now(-2))).contains("days ago"));
        // Far enough back that a date is more useful than a distance.
        assert!(when(Some("2020-03-01T00:00:00Z")).contains("2020"));
    }

    /// Future timestamps are real here — a trial end, a scheduled deletion —
    /// and must not read as "just now".
    #[test]
    fn describes_future_times() {
        let future = when(Some(&pro_core::days_from_now(3)));
        assert!(future.starts_with("in "), "got {future}");
        assert!(future.contains("days"));
    }

    /// The confirmation step must survive a page with no JavaScript, because
    /// the Content-Security-Policy on every one of these pages blocks inline
    /// handlers. A `<details>` holding the submit button is that step.
    #[test]
    fn confirmations_need_no_script() {
        let html = action_button(
            "/x",
            "Delete",
            "danger",
            Some("Delete this site?|It's permanent, and it cannot be undone."),
        );
        assert!(html.contains(r#"<details class="confirm">"#), "got {html}");
        assert!(html.contains("Delete this site?"));
        assert!(html.contains("It&#39;s permanent"), "the apostrophe is escaped: {html}");
        assert!(!html.contains("onsubmit"), "an inline handler would be blocked by the CSP");
        // Exactly one button actually posts; the summary only opens the box.
        assert_eq!(html.matches(r#"type="submit""#).count(), 1);
    }

    /// The account block in the rail is `<span class="avatar">A</span>` next
    /// to a `<div>` of name and address. Both rules that style that text were
    /// written as descendant selectors — `.who span`, `.who-link span` — and a
    /// span is what the avatar is, so they reached into the disc and overrode
    /// it: the initial lost the grid that centres it and went to the top-left
    /// corner, at the muted text colour, which on the primary disc is all but
    /// invisible.
    #[test]
    fn the_avatar_initial_is_not_styled_as_a_line_of_text() {
        let css = style();
        for rule in [".who span", ".who-link b, .who-link span"] {
            assert!(
                !css.contains(&format!("\n{rule} {{")),
                "{rule} styles the avatar as text; exclude it with :not(.avatar)"
            );
        }
        let text = declarations(css, ".who-link b, .who-link span:not(.avatar) {");
        assert!(text.contains("text-overflow: ellipsis"), "a long name is still clipped");
        assert!(declarations(css, ".who span:not(.avatar) {").contains("font-size: 11px"));
        // The disc still centres whatever it holds.
        let avatar = declarations(css, ".avatar {");
        assert!(avatar.contains("display: grid") && avatar.contains("place-items: center"), "{avatar}");
        // The markup those selectors are aimed at: the avatar is a sibling of
        // the text block, not inside it, which is why excluding it is the fix.
        let who = Who {
            name: "Ada Lovelace".into(),
            detail: "ada@example.com".into(),
            href: Some("/dashboard/account".into()),
            signout: "/signout".into(),
        };
        let rail = page(Page {
            title: "Sites",
            platform: "Vuuut",
            tag: None,
            brand_href: "/dashboard",
            search: None,
            nav: &[],
            who: Some(&who),
            flash: None,
            theme: Theme::Light,
            body: "",
        });
        assert!(
            rail.contains(r#"<span class="avatar">A</span><div><b>Ada Lovelace</b>"#),
            "the account block's shape changed; re-check the selectors above"
        );
    }

    /// The popover hangs below the row it belongs to, and a card clips itself
    /// to its rounded corners — so the one confirmation that matters most, the
    /// Delete row at the bottom of a site's Maintenance card, fell entirely
    /// outside the clip and the customer saw nothing happen. The card has to
    /// stop clipping while a confirmation is open.
    #[test]
    fn an_open_confirmation_is_not_clipped_by_its_card() {
        let css = style();
        assert!(
            declarations(css, ".card {").contains("overflow: hidden"),
            "if the card stopped clipping, the rule below is dead weight"
        );
        assert!(
            declarations(css, ".card:has(.confirm[open]) {").contains("overflow: visible"),
            "an open confirmation must be able to leave the card"
        );
        // On a phone the trailing buttons wrap, and a popover anchored to one
        // of them would hang off the right of the screen now that nothing
        // clips it. It is anchored to the row, which is the card's width.
        assert!(declarations(css, ".rows .row .confirm {").contains("position: static"));
        let mobile = declarations(css, ".rows .row .confirm .pop {");
        assert!(mobile.contains("left: 16px") && mobile.contains("right: 16px"), "got {mobile}");
        assert!(mobile.contains("width: auto"), "left+right+width is over-constrained");
    }

    /// Everything destructive is a POST, so nothing dangerous sits behind a
    /// URL a browser might prefetch.
    #[test]
    fn action_buttons_are_posts() {
        let html = action_button("/owner/sites/x/suspend", "Suspend", "danger", None);
        assert!(html.contains(r#"method="post""#));
        assert!(html.contains("<button"));
        assert!(!html.contains("<details"), "no confirmation was asked for");
    }

    #[test]
    fn pills_reflect_status() {
        assert!(tenant_pill(pro_core::TenantStatus::Active).contains("chip ok"));
        assert!(tenant_pill(pro_core::TenantStatus::Suspended).contains("chip bad"));
        assert!(tenant_pill(pro_core::TenantStatus::Provisioning).contains("chip warn"));
        assert!(domain_pill(pro_core::DomainStatus::Active).contains("chip ok"));
        assert!(domain_pill(pro_core::DomainStatus::Failed).contains("chip bad"));
        // The label comes from the model, so it stays consistent with the API.
        assert!(tenant_pill(pro_core::TenantStatus::Active).contains("Active"));
    }

    /// A domain chip describes the hostname, never the site's publication
    /// state — so on a site that is not serving the public it must not read as
    /// though visitors are getting the site.
    #[test]
    fn a_closed_site_shows_no_address_as_serving() {
        use pro_core::DomainStatus as D;

        for status in [D::Active, D::Verified] {
            let chip = domain_pill_closed(status);
            assert!(chip.contains("Not serving"), "got {chip}");
            assert!(chip.contains("chip idle"), "and it must not read as healthy: {chip}");
            assert!(!chip.contains("Live"), "got {chip}");
        }

        // A hostname that has not resolved yet keeps the instruction its owner
        // still has to act on.
        let pending = domain_pill_closed(D::Pending);
        assert!(pending.contains("Waiting for DNS"), "got {pending}");
        assert!(domain_pill_closed(D::Failed).contains("DNS not found"));
    }

    /// "Live" said the site was up. It was a statement about DNS and a
    /// certificate, and on a suspended site it was the opposite of the truth.
    #[test]
    fn a_connected_domain_does_not_claim_to_be_live() {
        let chip = domain_pill(pro_core::DomainStatus::Active);
        assert!(chip.contains("Connected"), "got {chip}");
        assert!(!chip.contains("Live"), "got {chip}");
    }

    /// A table's header may mark a column as numeric, and the class has to
    /// actually land — the alignment of every figure under it depends on it.
    #[test]
    fn tables_mark_their_numeric_columns() {
        let html = table(&["Site", "num:Members", "end:"], "<tr><td>x</td></tr>");
        assert!(html.contains(r#"<th class="num">Members</th>"#), "got {html}");
        assert!(html.contains(r#"<th class="end"></th>"#));
        assert!(html.contains("<th>Site</th>"));
    }

    #[test]
    fn an_auth_page_is_centred_and_has_no_rail() {
        let html = auth_page(
            "Sign in",
            "Vuuut",
            Theme::System,
            "Sign in",
            "Welcome back",
            None,
            "<p>form</p>",
            "",
        );
        assert!(html.contains(r#"<div class="auth">"#));
        assert!(!html.contains(r#"<aside class="rail">"#));
        assert!(html.contains(r#"class="system""#), "system resolves in CSS");
    }

    /// The public pages are the only ones a search engine might reach, and a
    /// control plane has nothing to index.
    #[test]
    fn pages_ask_not_to_be_indexed() {
        assert!(page(sample_page("", None, &[])).contains(r#"name="robots""#));
    }
}
