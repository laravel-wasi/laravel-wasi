use std::fmt;
use std::path::{Path, PathBuf};

use bytes::Bytes;

/// A file to [attach](super::PendingRequest::attach) to a request, which sends it in a multipart
/// form.
///
/// The test client's [`attach`](crate::testing::TestRequest::attach) also takes an attachment.
/// Unless you set the content type with [`mime`](Self::mime), the request guesses it from the
/// file name. A file that the application received converts into an attachment, so you may
/// forward it as it is.
///
/// ```
/// use laravel::http::client::Attachment;
///
/// let report = Attachment::from_path("storage/app/reports/q3.pdf");
/// let photo = Attachment::from_data(vec![0x89, 0x50, 0x4e, 0x47], "taylor.png");
/// let thumbnail = Attachment::from_data(vec![0x52, 0x49, 0x46, 0x46], "thumbnail")
///     .mime("image/webp");
/// ```
#[derive(Clone)]
#[must_use = "an attachment does nothing unless it's attached to a request"]
pub struct Attachment {
    #[doc(hidden)]
    pub file_name: String,
    mime: Option<String>,
    pub(super) source: Source,
}

#[derive(Clone)]
pub(super) enum Source {
    Data(Bytes),
    Path(PathBuf),
}

impl Attachment {
    /// A file on disk.
    ///
    /// The request streams the file as it's sent, rather than reading it into memory first, and
    /// reads it again for each retry. A relative path resolves against the application's base
    /// path. The request sends the file with the path's file name.
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let file_name = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into_owned());

        Self {
            file_name,
            mime: None,
            source: Source::Path(path.to_owned()),
        }
    }

    /// A file whose contents are in memory, sent with this file name.
    pub fn from_data(contents: impl Into<Bytes>, file_name: impl Into<String>) -> Self {
        Self {
            file_name: file_name.into(),
            mime: None,
            source: Source::Data(contents.into()),
        }
    }

    /// A file of this many kilobytes, of 1,024 bytes each, for testing an upload's size, such as
    /// with the `max_kilobytes` rule.
    ///
    /// The file's bytes are all zeros, so the application detects no content type from them. To
    /// test a rule that checks what a file contains, upload a real file or a
    /// [`fake_image`](Self::fake_image).
    ///
    /// ```no_run
    /// use laravel::http::client::Attachment;
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    ///
    /// app.post("/documents")
    ///     .attach("document", Attachment::fake("report.pdf", 6_000))
    ///     .await
    ///     .assert_invalid(&["document"]);
    /// # }
    /// ```
    pub fn fake(file_name: impl Into<String>, kilobytes: usize) -> Self {
        Self::from_data(vec![0; kilobytes.saturating_mul(1024)], file_name)
    }

    /// A PNG image with this width and height in pixels.
    ///
    /// Use it to test image uploads, such as with the `image` rule, or code that reads an image's
    /// dimensions.
    ///
    /// ```no_run
    /// use laravel::http::client::Attachment;
    /// # use laravel::testing::MakesHttpRequests;
    /// # async fn test(app: laravel::Application) {
    ///
    /// app.post("/avatar")
    ///     .attach("avatar", Attachment::fake_image("taylor.png", 640, 480))
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the file name doesn't end in `.png`, since the image is a PNG.
    #[track_caller]
    pub fn fake_image(file_name: impl Into<String>, width: u32, height: u32) -> Self {
        let file_name = file_name.into();
        assert!(
            Path::new(&file_name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("png")),
            "a fake image is a PNG, so its name ends in `.png`, not `{file_name}`: upload a fixture with `from_path` for other formats"
        );

        Self::from_data(png(width, height), file_name)
    }

    /// Send the file with this file name instead.
    ///
    /// A name with a line break or another control character fails the request with
    /// [`Error::Invalid`](super::Error::Invalid).
    pub fn named(mut self, file_name: impl Into<String>) -> Self {
        self.file_name = file_name.into();
        self
    }

    /// Send the file with this content type, rather than a type guessed from its file name.
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = Some(mime.into());
        self
    }

    /// The attachment's contents, resolving a relative path against `base_path`.
    #[doc(hidden)]
    pub async fn read(&self, base_path: &Path) -> Result<Bytes, super::Error> {
        match &self.source {
            Source::Data(contents) => Ok(contents.clone()),
            Source::Path(path) => super::body::read(&base_path.join(path)).await,
        }
    }

    #[doc(hidden)]
    pub fn content_type(&self) -> String {
        self.mime.clone().unwrap_or_else(|| {
            mime_guess::from_path(&self.file_name)
                .first_or_octet_stream()
                .essence_str()
                .to_owned()
        })
    }
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = match &self.source {
            Source::Data(contents) => format!("{} bytes", contents.len()),
            Source::Path(path) => path.display().to_string(),
        };

        f.debug_struct("Attachment")
            .field("file_name", &self.file_name)
            .field("content_type", &self.content_type())
            .field("source", &source)
            .finish()
    }
}

/// A white grayscale PNG, with its image data in uncompressed deflate blocks.
fn png(width: u32, height: u32) -> Vec<u8> {
    let row = usize::try_from(width).unwrap_or(usize::MAX).saturating_add(1);
    let rows = usize::try_from(height).unwrap_or(usize::MAX);
    let mut pixels = Vec::with_capacity(row.saturating_mul(rows));
    for _ in 0..rows {
        // Each row starts with filter type 0, none...
        pixels.push(0);
        pixels.resize(pixels.len() + row - 1, 0xff);
    }

    let mut zlib = vec![0x78, 0x01];
    let mut blocks = pixels.chunks(usize::from(u16::MAX)).peekable();
    if blocks.peek().is_none() {
        zlib.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(block) = blocks.next() {
        let length = u16::try_from(block.len()).expect("a block is at most `u16::MAX` bytes");
        zlib.push(u8::from(blocks.peek().is_none()));
        zlib.extend_from_slice(&length.to_le_bytes());
        zlib.extend_from_slice(&(!length).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(&pixels).to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // 8-bit grayscale, deflate, adaptive filtering, no interlacing...
    header.extend_from_slice(&[8, 0, 0, 0, 0]);

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", header.as_slice()), (b"IDAT", &zlib), (b"IEND", &[])] {
        let length = u32::try_from(data.len()).expect("a fake image fits in a PNG chunk");
        png.extend_from_slice(&length.to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32(kind.iter().chain(data)).to_be_bytes());
    }
    png
}

fn crc32<'a>(bytes: impl IntoIterator<Item = &'a u8>) -> u32 {
    let crc = bytes.into_iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            }
        })
    });
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1_u32, 0_u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_paths_and_types_from_names_unless_given() {
        let report = Attachment::from_path("storage/app/reports/q3.pdf");
        assert_eq!(report.file_name, "q3.pdf");
        assert_eq!(report.content_type(), "application/pdf");

        let renamed = report.named("report.csv");
        assert_eq!(renamed.content_type(), "text/csv");

        let blob = Attachment::from_data("...", "blob");
        assert_eq!(blob.content_type(), "application/octet-stream");
        assert_eq!(blob.mime("image/webp").content_type(), "image/webp");
    }
}
