//! Every shader's WGSL source, in one place.
//!
//! WGSL cannot import from another file, so code more than one shader needs is
//! kept in a prelude file and composed into each shader here, the way
//! `docs/rules/wgsl.md` describes. Every pipeline takes its source from a const in
//! this module, which is also the list the validation test below walks: a shader
//! not named here is never validated without a GPU.

/// One `const` per shader, the file under `shaders/` composed behind the shared
/// full-screen vertex stage, `fullscreen.wgsl`; and the list the validation test
/// walks. Both come from the one list below, so a name cannot be paired with
/// another shader's source.
macro_rules! shaders {
    ($($name:ident => $file:literal),+ $(,)?) => {
        $(
            pub(crate) const $name: &str = concat!(
                include_str!("shaders/fullscreen.wgsl"),
                include_str!(concat!("shaders/", $file))
            );
        )+

        /// Every composed shader, by the file it is built around.
        #[cfg(test)]
        const ALL: &[(&str, &str)] = &[$(($file, $name)),+];
    };
}

shaders! {
    BLEND => "blend.wgsl",
    CHROMA_KEY => "chroma_key.wgsl",
    COLOR_GRADE => "color_grade.wgsl",
    COLOR_MATRIX => "color_matrix.wgsl",
    COLOR_WHEELS => "color_wheels.wgsl",
    CROSSFADE => "crossfade.wgsl",
    CURVES => "curves.wgsl",
    DIP => "dip.wgsl",
    DISSOLVE => "dissolve.wgsl",
    FILM_GRAIN => "film_grain.wgsl",
    GAUSSIAN_BLUR => "gaussian_blur.wgsl",
    GLOW_BLEND => "glow_blend.wgsl",
    GLOW_EXTRACT => "glow_extract.wgsl",
    HSL => "hsl.wgsl",
    LUT => "lut.wgsl",
    MASK => "mask.wgsl",
    MOTION_BLUR => "motion_blur.wgsl",
    OVERLAY => "overlay.wgsl",
    P010_UPLOAD => "p010_upload.wgsl",
    SCALE => "scale.wgsl",
    SHARPEN => "sharpen.wgsl",
    TRANSFORM => "transform.wgsl",
    UNPREMULTIPLY => "unpremultiply.wgsl",
    VIGNETTE => "vignette.wgsl",
    WIPE => "wipe.wgsl",
    YUV_UPLOAD => "yuv_upload.wgsl",
    YUV_UPLOAD_10BIT => "yuv_upload_10bit.wgsl",
}

#[cfg(test)]
mod tests {
    use super::ALL;

    /// Files under `shaders/` that are composed into other shaders rather than built
    /// on their own, so they are validated as part of those.
    const PRELUDES: &[&str] = &["fullscreen.wgsl"];

    /// Every shader parses and validates, with no GPU adapter. The GPU tests skip
    /// without one, so before this test a shader that did not validate could pass a
    /// CI leg that has no GPU.
    #[test]
    fn every_shader_should_parse_and_validate_without_a_gpu() {
        let mut failures = Vec::new();
        for (name, source) in ALL {
            let module = match naga::front::wgsl::parse_str(source) {
                Ok(m) => m,
                Err(e) => {
                    failures.push(format!("{name}: {}", e.emit_to_string(source)));
                    continue;
                }
            };
            let mut validator = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            );
            if let Err(e) = validator.validate(&module) {
                failures.push(format!("{name}: {}", e.emit_to_string(source)));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A shader file this module does not name would never be validated, so adding
    /// one without a const here fails.
    #[test]
    fn every_shader_file_should_be_named_in_this_module() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shaders");
        let mut unnamed = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("the shader directory") {
            let file = entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            let listed =
                ALL.iter().any(|(name, _)| *name == file) || PRELUDES.contains(&file.as_str());
            if file.ends_with(".wgsl") && !listed {
                unnamed.push(file);
            }
        }
        assert!(
            unnamed.is_empty(),
            "shaders missing from shaders.rs: {unnamed:?}"
        );
    }
}
