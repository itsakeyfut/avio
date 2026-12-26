//! Every shader's WGSL source, in one place.
//!
//! WGSL cannot import from another file, so code more than one shader needs is
//! kept in a prelude file and composed into each shader here, the way
//! `docs/rules/wgsl.md` describes. Every pipeline takes its source from a const in
//! this module, which is also the list the validation test below walks: a shader
//! not named here is never validated without a GPU.

pub(crate) const BLEND: &str = include_str!("shaders/blend.wgsl");
pub(crate) const CHROMA_KEY: &str = include_str!("shaders/chroma_key.wgsl");
pub(crate) const COLOR_GRADE: &str = include_str!("shaders/color_grade.wgsl");
pub(crate) const COLOR_MATRIX: &str = include_str!("shaders/color_matrix.wgsl");
pub(crate) const COLOR_WHEELS: &str = include_str!("shaders/color_wheels.wgsl");
pub(crate) const CROSSFADE: &str = include_str!("shaders/crossfade.wgsl");
pub(crate) const CURVES: &str = include_str!("shaders/curves.wgsl");
pub(crate) const DIP: &str = include_str!("shaders/dip.wgsl");
pub(crate) const DISSOLVE: &str = include_str!("shaders/dissolve.wgsl");
pub(crate) const FILM_GRAIN: &str = include_str!("shaders/film_grain.wgsl");
pub(crate) const GAUSSIAN_BLUR: &str = include_str!("shaders/gaussian_blur.wgsl");
pub(crate) const GLOW_BLEND: &str = include_str!("shaders/glow_blend.wgsl");
pub(crate) const GLOW_EXTRACT: &str = include_str!("shaders/glow_extract.wgsl");
pub(crate) const HSL: &str = include_str!("shaders/hsl.wgsl");
pub(crate) const LUT: &str = include_str!("shaders/lut.wgsl");
pub(crate) const MASK: &str = include_str!("shaders/mask.wgsl");
pub(crate) const MOTION_BLUR: &str = include_str!("shaders/motion_blur.wgsl");
pub(crate) const OVERLAY: &str = include_str!("shaders/overlay.wgsl");
pub(crate) const P010_UPLOAD: &str = include_str!("shaders/p010_upload.wgsl");
pub(crate) const SCALE: &str = include_str!("shaders/scale.wgsl");
pub(crate) const SHARPEN: &str = include_str!("shaders/sharpen.wgsl");
pub(crate) const TRANSFORM: &str = include_str!("shaders/transform.wgsl");
pub(crate) const UNPREMULTIPLY: &str = include_str!("shaders/unpremultiply.wgsl");
pub(crate) const VIGNETTE: &str = include_str!("shaders/vignette.wgsl");
pub(crate) const WIPE: &str = include_str!("shaders/wipe.wgsl");
pub(crate) const YUV_UPLOAD: &str = include_str!("shaders/yuv_upload.wgsl");
pub(crate) const YUV_UPLOAD_10BIT: &str = include_str!("shaders/yuv_upload_10bit.wgsl");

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
    const PRELUDES: &[&str] = &[];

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
