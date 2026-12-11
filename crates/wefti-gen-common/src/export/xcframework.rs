use wefti_base::BString;

/// Select the XCFramework location when the consumer can use it, and the
/// library location otherwise. The paths are already quoted content.
pub(super) fn render(
    out: &mut BString,
    target: &[u8],
    key: &[u8],
    xcframework: &[u8],
    location: Option<&[u8]>,
) {
    let set_location = |out: &mut BString, path: &[u8]| {
        out.extend_from_slice(b"  set_property(TARGET ");
        super::target_argument(out, target);
        out.extend_from_slice(b" PROPERTY ");
        super::property_key(out, key);
        out.extend_from_slice(b" \"");
        out.extend_from_slice(path);
        out.extend_from_slice(b"\")\n");
    };
    out.extend_from_slice(b"if(NOT CMAKE_VERSION VERSION_LESS \"3.28\" AND IS_DIRECTORY \"");
    out.extend_from_slice(xcframework);
    out.extend_from_slice(b"\")\n");
    set_location(out, xcframework);
    if let Some(location) = location {
        out.extend_from_slice(b"else()\n");
        set_location(out, location);
    }
    out.extend_from_slice(b"endif()\n");
}
