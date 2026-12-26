pub(crate) mod legacy;
#[cfg(feature = "acl")]
pub(crate) mod native;

#[cfg(all(
    feature = "acl",
    any(target_os = "linux", target_os = "freebsd", target_os = "macos")
))]
pub use crate::utils::os::unix::acl::set_facl;
#[cfg(all(feature = "acl", windows))]
pub use crate::utils::os::windows::acl::set_facl;
