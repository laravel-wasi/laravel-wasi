//! The `inertia` configuration section.

use super::Section;

/// Inertia server-side rendering.
///
/// [`Inertia::from_env`] reads the section from the environment. Needs the `inertia` feature.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Inertia {
    /// Whether pages are rendered on the server. While the Vite dev server runs, Vite renders
    /// them. Otherwise, `bootstrap/ssr/app.js` renders them.
    #[env("INERTIA_SSR", default = false)]
    pub ssr: bool,
}
