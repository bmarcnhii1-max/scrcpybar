//! Embedded first-run payloads (mirrors C# SetupResources embedded resources).
//! Artifacts are copied into OUT_DIR by build.rs when present at build time;
//! absence disables the corresponding capability (degraded mode, ADR-010).

pub fn widget_msix() -> Option<&'static [u8]> {
    #[cfg(has_widget_payload)]
    {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/widget.msix")))
    }
    #[cfg(not(has_widget_payload))]
    {
        None
    }
}

pub fn widget_cer() -> Option<&'static [u8]> {
    #[cfg(has_widget_payload)]
    {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/widget.cer")))
    }
    #[cfg(not(has_widget_payload))]
    {
        None
    }
}

pub fn companion_apk() -> Option<&'static [u8]> {
    #[cfg(has_companion_apk)]
    {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/companion.apk")))
    }
    #[cfg(not(has_companion_apk))]
    {
        None
    }
}

pub fn applogo_png() -> Option<&'static [u8]> {
    #[cfg(has_applogo)]
    {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/applogo.png")))
    }
    #[cfg(not(has_applogo))]
    {
        None
    }
}

pub fn silence_wav() -> &'static [u8] {
    #[cfg(has_silence)]
    {
        include_bytes!(concat!(env!("OUT_DIR"), "/silence.wav"))
    }
    #[cfg(not(has_silence))]
    {
        &[]
    }
}

mod pinned_gen {
    include!(concat!(env!("OUT_DIR"), "/pinned.rs"));
}

pub fn bundled_lyrics() -> Vec<(String, String)> {
    pinned_gen::bundled_lyrics()
}