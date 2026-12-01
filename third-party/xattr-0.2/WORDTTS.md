# xattr 0.2.3

Source distribution from [crates.io](https://crates.io/crates/xattr/0.2.3), under the included MIT and Apache-2.0 licenses.

GPUI 0.2.2 uses `zed-async-tar` 0.5.0-zed, which depends on xattr 0.2.3. The local patch uses the platform's `ENODATA` on Linux and Android so those targets build with current libc. Remove it once GPUI's archive dependency no longer requires this version of xattr.
