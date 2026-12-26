//! Every shader's WGSL source, in one place.
//!
//! WGSL cannot import from another file, so code more than one shader needs is
//! kept in a prelude file and composed into each shader here, the way
//! `docs/rules/wgsl.md` describes. Every pipeline takes its source from a const in
//! this module, which is also the list the validation test below walks: a shader
//! not named here is never validated without a GPU.

/// The files under `shaders/`, in order, behind the shared full-screen vertex stage,
/// `fullscreen.wgsl`. Preludes come before the shader that uses them.
macro_rules! full_screen {
    ($($file:literal),+) => {
        concat!(
            include_str!("shaders/fullscreen.wgsl"),
            $(include_str!(concat!("shaders/", $file))),+
        )
    };
}

pub(crate) const BLEND: &str = full_screen!("hsl_common.wgsl", "blend.wgsl");
pub(crate) const CHROMA_KEY: &str = full_screen!("chroma_key.wgsl");
pub(crate) const COLOR_GRADE: &str = full_screen!("color_grade.wgsl");
pub(crate) const COLOR_MATRIX: &str = full_screen!("color_matrix.wgsl");
pub(crate) const COLOR_WHEELS: &str = full_screen!("color_wheels.wgsl");
pub(crate) const CROSSFADE: &str = full_screen!("crossfade.wgsl");
pub(crate) const CURVES: &str = full_screen!("curves.wgsl");
pub(crate) const DIP: &str = full_screen!("dip.wgsl");
pub(crate) const DISSOLVE: &str = full_screen!("dissolve.wgsl");
pub(crate) const FILM_GRAIN: &str = full_screen!("film_grain.wgsl");
pub(crate) const GAUSSIAN_BLUR: &str = full_screen!("gaussian_blur.wgsl");
pub(crate) const GLOW_BLEND: &str = full_screen!("glow_blend.wgsl");
pub(crate) const GLOW_EXTRACT: &str = full_screen!("glow_extract.wgsl");
pub(crate) const HSL: &str = full_screen!("hsl_common.wgsl", "hsl.wgsl");
pub(crate) const LUT: &str = full_screen!("lut.wgsl");
pub(crate) const MASK: &str = full_screen!("mask.wgsl");
pub(crate) const MOTION_BLUR: &str = full_screen!("motion_blur.wgsl");
pub(crate) const OVERLAY: &str = full_screen!("overlay.wgsl");
pub(crate) const P010_UPLOAD: &str = full_screen!("p010_upload.wgsl");
pub(crate) const SCALE: &str = full_screen!("scale.wgsl");
pub(crate) const SHARPEN: &str = full_screen!("sharpen.wgsl");
pub(crate) const TRANSFORM: &str = full_screen!("transform.wgsl");
pub(crate) const UNPREMULTIPLY: &str = full_screen!("unpremultiply.wgsl");
pub(crate) const VIGNETTE: &str = full_screen!("vignette.wgsl");
pub(crate) const WIPE: &str = full_screen!("wipe.wgsl");
pub(crate) const YUV_UPLOAD: &str = full_screen!("yuv_upload.wgsl");
pub(crate) const YUV_UPLOAD_10BIT: &str = full_screen!("yuv_upload_10bit.wgsl");

/// Every composed shader, by the file it is built around.
#[cfg(test)]
const ALL: &[(&str, &str)] = &[
    ("blend.wgsl", BLEND),
    ("chroma_key.wgsl", CHROMA_KEY),
    ("color_grade.wgsl", COLOR_GRADE),
    ("color_matrix.wgsl", COLOR_MATRIX),
    ("color_wheels.wgsl", COLOR_WHEELS),
    ("crossfade.wgsl", CROSSFADE),
    ("curves.wgsl", CURVES),
    ("dip.wgsl", DIP),
    ("dissolve.wgsl", DISSOLVE),
    ("film_grain.wgsl", FILM_GRAIN),
    ("gaussian_blur.wgsl", GAUSSIAN_BLUR),
    ("glow_blend.wgsl", GLOW_BLEND),
    ("glow_extract.wgsl", GLOW_EXTRACT),
    ("hsl.wgsl", HSL),
    ("lut.wgsl", LUT),
    ("mask.wgsl", MASK),
    ("motion_blur.wgsl", MOTION_BLUR),
    ("overlay.wgsl", OVERLAY),
    ("p010_upload.wgsl", P010_UPLOAD),
    ("scale.wgsl", SCALE),
    ("sharpen.wgsl", SHARPEN),
    ("transform.wgsl", TRANSFORM),
    ("unpremultiply.wgsl", UNPREMULTIPLY),
    ("vignette.wgsl", VIGNETTE),
    ("wipe.wgsl", WIPE),
    ("yuv_upload.wgsl", YUV_UPLOAD),
    ("yuv_upload_10bit.wgsl", YUV_UPLOAD_10BIT),
];

#[cfg(test)]
mod tests {
    use super::ALL;

    /// Files under `shaders/` that are composed into other shaders rather than built
    /// on their own, so they are validated as part of those.
    const PRELUDES: &[&str] = &["fullscreen.wgsl", "hsl_common.wgsl"];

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
