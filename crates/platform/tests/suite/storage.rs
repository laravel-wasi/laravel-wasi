//! Shared D5 storage integration suite exercising `laravel::storage::Disk` over
//! `laravel_platform::blob_storage::PlatformBlobBackend` (live Cloudflare R2 in `workerd`).

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use laravel_platform::Platform;
use laravel_platform::blob_storage::disk_from_platform;

pub async fn run(platform: &dyn Platform, bucket: &str) -> (bool, String) {
    let mut report = String::new();
    let mut all_ok = true;

    let mut record = |name: &str, res: Result<(), String>| match res {
        Ok(()) => report.push_str(&format!("ok   storage::{name}\n")),
        Err(err) => {
            all_ok = false;
            report.push_str(&format!("FAIL storage::{name}: {err}\n"));
        }
    };

    let disk = match disk_from_platform(platform, bucket) {
        Ok(disk) => disk,
        Err(err) => {
            record("open_bucket", Err(err.to_string()));
            return (false, report);
        }
    };

    record(
        "put_get_metadata_and_delete",
        async {
            let key = "d5/hello.txt";
            disk.put(key, "hello from r2").await.map_err(|e| e.to_string())?;
            if !disk.exists(key).await.map_err(|e| e.to_string())? {
                return Err("expected key to exist".into());
            }
            let got = disk.get(key).await.map_err(|e| e.to_string())?;
            if got.as_ref() != b"hello from r2" {
                return Err(format!("unexpected bytes: {got:?}"));
            }
            let size = disk.size(key).await.map_err(|e| e.to_string())?;
            if size != 13 {
                return Err(format!("expected size 13, got {size}"));
            }
            let mime = disk.mime_type(key).await.map_err(|e| e.to_string())?;
            if mime.as_deref() != Some("text/plain") {
                return Err(format!("expected text/plain, got {mime:?}"));
            }
            disk.delete(key).await.map_err(|e| e.to_string())?;
            if !disk.missing(key).await.map_err(|e| e.to_string())? {
                return Err("expected key to be missing after delete".into());
            }
            Ok(())
        }
        .await,
    );

    record(
        "streams_copy_move_list_and_url",
        async {
            let chunks = vec![
                Ok::<Bytes, std::io::Error>(Bytes::from_static(b"part1:")),
                Ok(Bytes::from_static(b"part2")),
            ];
            disk.write_stream("d5/dir/stream.txt", futures_util::stream::iter(chunks))
                .await
                .map_err(|e| e.to_string())?;

            let opened = disk.read_stream("d5/dir/stream.txt").await.map_err(|e| e.to_string())?;
            let parts: Vec<Bytes> = opened.stream.try_collect().await.map_err(|e| e.to_string())?;
            let flat: Vec<u8> = parts.into_iter().flat_map(|b| b.to_vec()).collect();
            if flat != b"part1:part2" {
                return Err(format!("unexpected stream bytes: {flat:?}"));
            }

            disk.copy("d5/dir/stream.txt", "d5/dir/copied.txt")
                .await
                .map_err(|e| e.to_string())?;
            disk.move_to("d5/dir/copied.txt", "d5/dir/moved.txt")
                .await
                .map_err(|e| e.to_string())?;
            if !disk.missing("d5/dir/copied.txt").await.map_err(|e| e.to_string())? {
                return Err("copied.txt should be gone after move_to".into());
            }

            // R2 dashboard folder markers (`d5/dir/`) must not be listed as files.
            platform
                .blob(bucket)
                .map_err(|e| e.to_string())?
                .put("d5/dir/", Vec::new(), None)
                .await
                .map_err(|e| e.to_string())?;

            let files: Vec<String> = disk.files("d5/dir").try_collect().await.map_err(|e| e.to_string())?;
            if files != vec!["d5/dir/moved.txt", "d5/dir/stream.txt"] {
                return Err(format!("unexpected files listing: {files:?}"));
            }

            // Separately opened handles to the same bucket must refuse self-move and keep the object intact.
            let second_handle = disk_from_platform(platform, bucket).map_err(|e| e.to_string())?;
            if disk.move_to_disk(&second_handle, "d5/dir/moved.txt").await.is_ok() {
                return Err("expected self-move across two handles to the same bucket to fail".into());
            }
            let intact = disk.get("d5/dir/moved.txt").await.map_err(|e| e.to_string())?;
            if intact.as_ref() != b"part1:part2" {
                return Err(format!("self-move corrupted object: {intact:?}"));
            }

            let public = disk.with_public_url("https://r2.example.com/");
            let url = public.url("d5/dir/my file.txt").map_err(|e| e.to_string())?;
            if url != "https://r2.example.com/d5/dir/my%20file.txt" {
                return Err(format!("unexpected public url: {url}"));
            }

            disk.delete_directory("d5").await.map_err(|e| e.to_string())?;
            // Clean up the raw folder marker directly too.
            platform
                .blob(bucket)
                .map_err(|e| e.to_string())?
                .delete("d5/dir/")
                .await
                .map_err(|e| e.to_string())?;
            if disk.directory_exists("d5").await.map_err(|e| e.to_string())? {
                return Err("expected d5 directory to be empty after delete_directory".into());
            }
            Ok(())
        }
        .await,
    );

    (all_ok, report)
}
