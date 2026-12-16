use std::io::Read;
use std::path::Path;

use super::ThemeConfig;

const LOGO_MAX_BYTES: u64 = 256 * 1024;

pub(crate) fn read_logo_file(raw: &str) -> Result<Vec<u8>, String> {
    let path = super::scheme::expand_home(Path::new(raw));
    if !path.is_file() {
        return Err(format!(
            "reading provider logo `{}`: it is missing or is not a regular file",
            path.display()
        ));
    }
    let file = std::fs::File::open(&path)
        .map_err(|err| format!("reading provider logo `{}`: {err}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(LOGO_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("reading provider logo `{}`: {err}", path.display()))?;
    if bytes.len() as u64 > LOGO_MAX_BYTES {
        return Err(format!(
            "provider logo `{}` is over the {} KiB cap",
            path.display(),
            LOGO_MAX_BYTES / 1024
        ));
    }
    Ok(bytes)
}

pub(crate) fn parse_logo_svg(bytes: &[u8], color: [u8; 3]) -> Result<resvg::usvg::Tree, String> {
    let [red, green, blue] = color;
    let options = resvg::usvg::Options {
        resources_dir: None,
        style_sheet: Some(format!("svg {{ color: #{red:02x}{green:02x}{blue:02x} }}")),
        ..resvg::usvg::Options::default()
    };
    let resolvers = resvg::usvg::Resolvers {
        image_href: resvg::usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(|_, _, _| None),
        },
    };
    resvg::usvg::Tree::from_data(bytes, &options, &resolvers).map_err(|err| err.to_string())
}

pub(super) fn validate_logos(theme: &ThemeConfig) -> Vec<String> {
    theme
        .providers
        .iter()
        .filter_map(|(kind, style)| Some((kind, style.logo.as_deref()?)))
        .filter(|(_, raw)| !raw.is_empty())
        .filter_map(|(kind, raw)| {
            let error = read_logo_file(raw)
                .and_then(|bytes| {
                    parse_logo_svg(&bytes, [0; 3]).map(|_| ()).map_err(|err| {
                        let path = super::scheme::expand_home(Path::new(raw));
                        format!("provider logo `{}` is not valid SVG: {err}", path.display())
                    })
                })
                .err()?;
            Some(format!(
                "{error}; the sidebar draws {kind} as if `[theme.providers.{kind}] logo` were \
                 unset until the file is fixed or the key removed"
            ))
        })
        .collect()
}
