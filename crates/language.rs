//! German on a German Windows, English on every other. Part of each program that
//! shows texts. Both languages stand side by side, so none can be forgotten.

/// A fixed text.
macro_rules! tr {
    ($english:expr, $german:expr $(,)?) => {
        if crate::language::german() {
            $german
        } else {
            $english
        }
    };
}

/// A text with values in it, as for `format!`.
macro_rules! trf {
    ($english:literal, $german:literal $($values:tt)*) => {
        if crate::language::german() {
            format!($german $($values)*)
        } else {
            format!($english $($values)*)
        }
    };
}

/// `TUNPLORER_LANGUAGE=de` or `en` overrides Windows, for trying the other one.
#[cfg(not(test))]
pub fn german() -> bool {
    use std::sync::OnceLock;
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

    const LANG_GERMAN: u16 = 0x07;
    static GERMAN: OnceLock<bool> = OnceLock::new();
    *GERMAN.get_or_init(|| match std::env::var("TUNPLORER_LANGUAGE").as_deref() {
        Ok("de") => true,
        Ok("en") => false,
        // The lower ten bits are the language, the others the country.
        // SAFETY: plain call without arguments.
        _ => unsafe { GetUserDefaultUILanguage() & 0x3FF == LANG_GERMAN },
    })
}

#[cfg(test)]
thread_local! {
    /// Tests expect English, whatever Windows speaks.
    pub static GERMAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn german() -> bool {
    GERMAN.get()
}
