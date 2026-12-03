//! The parts of HTTP that the core and the database need: status codes, absolute URLs, and
//! pagination head metadata.

pub mod status;
pub mod url;
pub use ::http::StatusCode;

/// A paginated collection that supplies canonical, previous, and next page links to
/// `Head::paginated`.
///
/// Laravel implements this trait for `Paginator`, `SimplePaginator`, and `CursorPaginator`.
pub trait Paginated {
    /// The query parameter name used for pagination, such as `"page"` or `"cursor"`.
    fn page_param(&self) -> &str;

    /// The URL of the previous page, or `None` on the first page.
    fn previous_page_url(&self) -> Option<String>;

    /// The URL of the next page, or `None` on the last page.
    fn next_page_url(&self) -> Option<String>;
}
