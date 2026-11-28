//! Async XDG Desktop Portal `FileChooser.OpenFile` helper for selecting local
//! files to upload over SFTP.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use futures_lite::StreamExt;
use winit::event_loop::EventLoopProxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::desktop::{Event, PaneId};

static PICKER_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(in crate::desktop) struct SshUploadPicked {
    pub(in crate::desktop) pane_id: PaneId,
    pub(in crate::desktop) session_key: String,
    pub(in crate::desktop) remote_dir: String,
    pub(in crate::desktop) result: Result<Vec<PathBuf>, String>,
}

pub(in crate::desktop) fn open_upload_picker(
    pane_id: PaneId,
    session_key: String,
    remote_dir: String,
    proxy: EventLoopProxy<Event>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("lune-file-picker".into())
        .spawn(move || {
            let result = pollster::block_on(pick_files_portal()).map_err(|err| err.to_string());
            let _ = proxy.send_event(Event::SshUploadPicked(SshUploadPicked {
                pane_id,
                session_key,
                remote_dir,
                result,
            }));
        })?;
    Ok(())
}

async fn pick_files_portal() -> zbus::Result<Vec<PathBuf>> {
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(10))
        .build()
        .await?;

    let unique = connection
        .unique_name()
        .ok_or_else(|| zbus::Error::Failure("D-Bus connection has no unique name".into()))?;
    let sender_segment = unique.trim_start_matches(':').replace('.', "_");
    let seq = PICKER_SEQ.fetch_add(1, Ordering::Relaxed);
    let token = format!("lune_upload_{}_{}", std::process::id(), seq);
    let expected_path = format!("/org/freedesktop/portal/desktop/request/{sender_segment}/{token}");

    let request_proxy = zbus::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        expected_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;
    let mut responses = request_proxy.receive_signal("Response").await?;

    let chooser = zbus::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .await?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("multiple", Value::from(true));
    options.insert("accept_label", Value::from("Upload"));

    let returned_path: OwnedObjectPath = chooser
        .call(
            "OpenFile",
            &("", "Upload Files to Remote Directory", options),
        )
        .await?;

    // If the portal returned a different request object path than predicted,
    // subscribe to that path as a fallback.
    let mut fallback_stream = if returned_path.as_str() != expected_path {
        let alt_proxy = zbus::Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            returned_path.as_str(),
            "org.freedesktop.portal.Request",
        )
        .await?;
        Some(alt_proxy.receive_signal("Response").await?)
    } else {
        None
    };

    let signal = if let Some(alt) = fallback_stream.as_mut() {
        alt.next().await
    } else {
        responses.next().await
    };

    let Some(signal) = signal else {
        return Ok(Vec::new());
    };

    let (response_code, results): (u32, HashMap<String, OwnedValue>) =
        signal.body().deserialize()?;
    if response_code != 0 {
        // User cancelled (1) or dialog dismissed (2).
        return Ok(Vec::new());
    }

    let Some(uris_value) = results.get("uris") else {
        return Ok(Vec::new());
    };
    let uris = Vec::<String>::try_from(uris_value.try_clone()?)
        .map_err(|err| zbus::Error::Failure(format!("Invalid file URI list: {err}")))?;

    let paths = uris.iter().filter_map(|uri| decode_file_uri(uri)).collect();
    Ok(paths)
}

fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let encoded = &rest.as_bytes()[slash..];
    let mut out = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        if encoded[i] == b'%' {
            let hi = hex_nibble(*encoded.get(i + 1)?)?;
            let lo = hex_nibble(*encoded.get(i + 2)?)?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            if encoded[i] == 0 {
                return None;
            }
            out.push(encoded[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(OsString::from_vec(out)))
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_encoded_file_uris_and_rejects_remote_or_nul() {
        assert_eq!(
            decode_file_uri("file:///tmp/my%20file%231.txt"),
            Some(PathBuf::from("/tmp/my file#1.txt"))
        );
        assert_eq!(
            decode_file_uri("file://localhost/tmp/a%20b.tar.gz"),
            Some(PathBuf::from("/tmp/a b.tar.gz"))
        );
        assert_eq!(decode_file_uri("file://other-host/tmp/a.txt"), None);
        assert_eq!(decode_file_uri("file:///tmp/bad%00name"), None);
        assert_eq!(decode_file_uri("https://example.com/a.txt"), None);
    }
}
