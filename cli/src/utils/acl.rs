pub(crate) mod legacy;

#[cfg(all(
    feature = "acl",
    any(target_os = "linux", target_os = "freebsd", target_os = "macos")
))]
pub use crate::utils::os::unix::acl::*;
#[cfg(all(feature = "acl", windows))]
pub use crate::utils::os::windows::acl::*;
