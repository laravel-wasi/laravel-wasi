use std::io;
use std::sync::{Mutex, PoisonError};

use super::Console;
use super::theme::Status;

mod update;
pub use update::ProgressUpdate;

/// A spinner or progress bar on stderr, from [`Console::spinner`] or [`Console::progress`].
///
/// End it with [`finish`](Self::finish), [`cancel`](Self::cancel), or [`fail`](Self::fail).
/// Dropping it unfinished clears the animation and writes a cancellation message. It borrows the
/// [`Console`], so no other output or prompt can run while it's shown.
///
/// Redirected stderr, tests, `NO_COLOR`, and `--no-interaction` get no animation. Instead, the
/// console writes a plain line when the progress starts and another when it ends. `-q` suppresses
/// both lines.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let mut progress = console.progress(3, "Importing records...")?;
///
/// for _ in 0..3 {
///     // Import a record here...
///     progress.advance(1);
/// }
///
/// progress.finish("Imported three records.")?;
/// # Ok(()) }
/// ```
#[must_use = "keep the progress handle alive until the operation completes"]
pub struct Progress<'a> {
    output: ProgressOutput<'a>,
    updates: ProgressUpdate,
}

impl std::fmt::Debug for Progress<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("updates", &self.updates)
            .finish_non_exhaustive()
    }
}

impl Console {
    /// Start a spinner for work whose length is unknown.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let spinner = console.spinner("Connecting...")?;
    /// // Connect to the service here...
    /// spinner.finish("Connected.")?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the plain start line can't be written.
    pub fn spinner(&mut self, message: impl Into<String>) -> io::Result<Progress<'_>> {
        Progress::new(self, None, message.into())
    }

    /// Start a progress bar that counts up to `total`.
    ///
    /// The [`Progress`] documentation has an example.
    ///
    /// # Errors
    ///
    /// Fails when the plain start line can't be written.
    pub fn progress(&mut self, total: u64, message: impl Into<String>) -> io::Result<Progress<'_>> {
        Progress::new(self, Some(total), message.into())
    }

    /// Show a spinner while an async operation runs, and return the operation's result.
    ///
    /// The operation runs on the command's task, in its application context. When the operation
    /// fails, the spinner ends with `Failed: ` and the error's message, or with `Cancelled: ` for
    /// [`PromptError::Cancelled`](super::PromptError::Cancelled). If the future is dropped or the
    /// operation panics, the console clears the spinner and writes a cancellation message.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let count = console
    ///     .spin("Counting subscribers...", || async {
    ///         // Query the subscribers here...
    ///         Ok(42)
    ///     })
    ///     .await?;
    ///
    /// console.info(format!("Found {count} subscribers."));
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the operation's error, or the error from writing a plain start or finish line.
    pub async fn spin<T, F, Fut>(&mut self, message: impl Into<String>, work: F) -> crate::Result<T>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = crate::Result<T>> + Send,
    {
        let message = message.into();
        let spinner = self.spinner(message.clone())?;

        match work().await {
            Ok(value) => {
                spinner.finish(message)?;

                Ok(value)
            }
            Err(error) => {
                spinner.finish_with_error(&message, &error);

                Err(error)
            }
        }
    }

    /// Run a callback for each item in turn, advancing a progress bar after each one succeeds.
    ///
    /// The iterator must know its exact length. Each callback receives the item and a
    /// [`ProgressUpdate`] for changing the label and hint, and it runs in the command's
    /// application context. The method returns the callbacks' results in input order.
    ///
    /// An error stops the loop and ends the bar with `Failed: `, or with `Cancelled: ` for
    /// [`PromptError::Cancelled`](super::PromptError::Cancelled). A panic or a dropped future
    /// cancels the bar.
    ///
    /// ```no_run
    /// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
    /// let users = ["Taylor", "Jess"];
    ///
    /// let results = console
    ///     .progress_each("Updating users", users, |name, mut progress| async move {
    ///         progress.message(format!("Updating {name}")).hint("Saving profile...");
    ///         // Save the profile here...
    ///         Ok(name.to_uppercase())
    ///     })
    ///     .await?;
    ///
    /// assert_eq!(results, ["TAYLOR", "JESS"]);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first callback error, or the error from writing a plain start or finish line.
    pub async fn progress_each<I, F, Fut, T>(
        &mut self,
        message: impl Into<String>,
        items: I,
        mut work: F,
    ) -> crate::Result<Vec<T>>
    where
        I: IntoIterator + Send,
        I::IntoIter: ExactSizeIterator + Send,
        I::Item: Send,
        F: FnMut(I::Item, ProgressUpdate) -> Fut + Send,
        Fut: Future<Output = crate::Result<T>> + Send,
        T: Send,
    {
        let message = message.into();
        let items = items.into_iter();
        let mut progress = self.progress(items.len() as u64, message.clone())?;
        let mut results = Vec::new();

        for item in items {
            match work(item, progress.updates.copy()).await {
                Ok(result) => {
                    progress.advance(1);
                    results.push(result);
                }
                Err(error) => {
                    let message = progress.updates.current_message();
                    progress.finish_with_error(&message, &error);

                    return Err(error);
                }
            }
        }

        progress.finish(message)?;

        Ok(results)
    }

    /// Start a group of progress bars and spinners under one heading.
    ///
    /// The [`ProgressGroup`] documentation explains how the group's bars run at once and how the
    /// group ends.
    ///
    /// # Errors
    ///
    /// Fails when the plain heading can't be written.
    pub fn progress_group(&mut self, message: impl Into<String>) -> io::Result<ProgressGroup<'_>> {
        ProgressGroup::new(self, message.into())
    }
}

impl<'a> Progress<'a> {
    fn new(console: &'a mut Console, length: Option<u64>, message: String) -> io::Result<Self> {
        let display = if console.animates_progress() {
            console.space_after_prompt()?;
            let display = length.map_or_else(cliclack::spinner, cliclack::progress_bar);
            display.start(&message);
            Some(display)
        } else {
            console.write_status(&message)?;
            None
        };

        Ok(Self {
            output: ProgressOutput::Console(console),
            updates: ProgressUpdate::new(display, length, message),
        })
    }

    /// Add `amount` to the bar's count, up to its total. Does nothing for a spinner.
    pub fn advance(&mut self, amount: u64) {
        self.updates.advance(amount);
    }

    /// Change the label shown next to the bar or spinner.
    ///
    /// Plain output still writes only the start and finish lines.
    ///
    /// ```no_run
    /// # fn example(console: &mut laravel::console::Console) -> std::io::Result<()> {
    /// let mut progress = console.progress(3, "Importing...")?;
    ///
    /// progress.message("Importing users").hint("Saving profiles...");
    /// progress.finish("Imported.")?;
    /// # Ok(()) }
    /// ```
    pub fn message(&mut self, message: impl Into<String>) -> &mut Self {
        self.updates.message(message);

        self
    }

    /// Show a muted hint below the bar or spinner. An empty string clears it.
    ///
    /// See [`message`](Self::message) for an example.
    pub fn hint(&mut self, hint: impl Into<String>) -> &mut Self {
        self.updates.hint(hint);

        self
    }

    /// The current completed count, or zero for a spinner.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.updates.position()
    }

    /// The total count, or `None` for a spinner.
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        self.updates.length()
    }

    /// End the bar or spinner as a success, with a final message.
    ///
    /// # Errors
    ///
    /// Fails when the plain finish line can't be written.
    pub fn finish(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Success)
    }

    /// End the bar or spinner as cancelled, with a final message.
    ///
    /// This method doesn't change the command's exit status.
    ///
    /// # Errors
    ///
    /// Fails when the plain finish line can't be written.
    pub fn cancel(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Cancelled)
    }

    /// End the bar or spinner as failed, with a final message.
    ///
    /// This method doesn't fail the command. To fail the command, return an error or a non-zero
    /// status.
    ///
    /// # Errors
    ///
    /// Fails when the plain finish line can't be written.
    pub fn fail(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Failed)
    }

    fn finish_with_error(mut self, message: &str, error: &crate::Error) {
        let (label, end) = match error.downcast_ref::<super::PromptError>() {
            Some(super::PromptError::Cancelled) => ("Cancelled", End::Cancelled),
            _ => ("Failed", End::Failed),
        };

        let _ = self.end(&format!("{label}: {message}"), end);
    }

    fn end(&mut self, message: &str, end: End) -> io::Result<()> {
        if !self.updates.close() {
            return Ok(());
        }

        if let ProgressOutput::Group(group) = &self.output {
            group.record(end);
        }

        if let Some(display) = self.updates.display() {
            match end {
                End::Success => display.stop(message),
                End::Cancelled => display.cancel(message),
                End::Failed => display.error(message),
            }
            Ok(())
        } else {
            self.output.write(message)
        }
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        let message = format!("Cancelled: {}", self.updates.current_message());
        let _ = self.end(&message, End::Cancelled);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    Success,
    Cancelled,
    Failed,
}

enum ProgressOutput<'a> {
    Console(&'a mut Console),
    Group(&'a dyn GroupOutput),
}

impl ProgressOutput<'_> {
    fn write(&mut self, message: &str) -> io::Result<()> {
        match self {
            Self::Console(console) => console.write_status(message),
            Self::Group(group) => group.write(message),
        }
    }
}

trait GroupOutput: Send + Sync {
    fn write(&self, message: &str) -> io::Result<()>;
    fn record(&self, end: End);
}

/// Progress bars and spinners shown together under one heading, from
/// [`Console::progress_group`].
///
/// Each bar or spinner borrows the group, so finish them before you finish the group. The group
/// borrows the [`Console`], so no other output can run while it's shown. Dropping an unfinished
/// group cancels it.
///
/// If a bar or spinner in the group is cancelled or fails, the whole group ends cancelled or
/// failed, even when you call [`finish`](Self::finish). On a terminal, the group ends with a
/// closing message that has the same marker as [`Console::success`], [`Console::warn`], or
/// [`Console::error`]. Plain output has no animation. It writes the heading and the start and
/// finish lines of each bar and spinner to stderr.
///
/// ```no_run
/// # async fn example(console: &mut laravel::console::Console) -> laravel::Result<()> {
/// let group = console.progress_group("Preparing application")?;
/// let assets = group.spinner("Building assets...")?;
/// let mut records = group.progress(3, "Importing records...")?;
///
/// for _ in 0..3 {
///     records.advance(1);
/// }
///
/// records.finish("Records imported.")?;
/// assets.finish("Assets built.")?;
/// group.finish("Application ready.")?;
/// # Ok(()) }
/// ```
#[must_use = "keep the group alive until its operations complete"]
pub struct ProgressGroup<'a> {
    console: Mutex<&'a mut Console>,
    display: Option<cliclack::MultiProgress>,
    message: String,
    outcome: Mutex<End>,
    finished: bool,
}

impl std::fmt::Debug for ProgressGroup<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressGroup")
            .field("message", &self.message)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl<'a> ProgressGroup<'a> {
    fn new(console: &'a mut Console, message: String) -> io::Result<Self> {
        let display = if console.animates_progress() {
            console.space_after_prompt()?;
            Some(cliclack::multi_progress(&message))
        } else {
            console.write_status(&message)?;
            None
        };

        Ok(Self {
            console: Mutex::new(console),
            display,
            message,
            outcome: Mutex::new(End::Success),
            finished: false,
        })
    }

    /// Start a spinner in this group, alongside the group's other bars and spinners.
    ///
    /// # Errors
    ///
    /// Fails when the plain start line can't be written.
    pub fn spinner(&self, message: impl Into<String>) -> io::Result<Progress<'_>> {
        self.add(None, message.into())
    }

    /// Start a progress bar in this group that counts up to `total`.
    ///
    /// The [`ProgressGroup`] documentation has an example.
    ///
    /// # Errors
    ///
    /// Fails when the plain start line can't be written.
    pub fn progress(&self, total: u64, message: impl Into<String>) -> io::Result<Progress<'_>> {
        self.add(Some(total), message.into())
    }

    fn add(&self, length: Option<u64>, message: String) -> io::Result<Progress<'_>> {
        let display = if let Some(group) = &self.display {
            let bar = length.map_or_else(cliclack::spinner, cliclack::progress_bar);
            let bar = group.add(bar);
            bar.start(&message);
            Some(bar)
        } else {
            self.write(&message)?;
            None
        };

        Ok(Progress {
            output: ProgressOutput::Group(self),
            updates: ProgressUpdate::new(display, length, message),
        })
    }

    /// End the group with a final message.
    ///
    /// The group ends cancelled or failed if one of its bars or spinners did. This method doesn't
    /// change the command's exit status.
    ///
    /// # Errors
    ///
    /// Fails when the final message can't be written.
    pub fn finish(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Success)
    }

    /// End the group as cancelled, with a final message, or as failed if one of its bars or
    /// spinners failed.
    ///
    /// # Errors
    ///
    /// Fails when the final message can't be written.
    pub fn cancel(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Cancelled)
    }

    /// End the group as failed, with a final message.
    ///
    /// This method doesn't fail the command. To fail the command, return an error or a non-zero
    /// status.
    ///
    /// # Errors
    ///
    /// Fails when the final message can't be written.
    pub fn fail(mut self, message: impl AsRef<str>) -> io::Result<()> {
        self.end(message.as_ref(), End::Failed)
    }

    fn end(&mut self, message: &str, end: End) -> io::Result<()> {
        self.finished = true;
        self.record(end);

        if let Some(display) = &self.display {
            let outcome = *self.outcome.get_mut().unwrap_or_else(PoisonError::into_inner);
            let status = match outcome {
                End::Success => {
                    display.stop();
                    Status::Success
                }
                End::Cancelled => {
                    display.cancel();
                    Status::Warning
                }
                End::Failed => {
                    display.cancel();
                    Status::Error
                }
            };
            let marker = status.paint(super::color::Colors::stderr());
            console::Term::stderr().write_line(&format!("{marker} {message}"))
        } else {
            self.write(message)
        }
    }
}

impl GroupOutput for ProgressGroup<'_> {
    fn write(&self, message: &str) -> io::Result<()> {
        self.console
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_status(message)
    }

    fn record(&self, end: End) {
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        *outcome = (*outcome).max(end);
    }
}

impl Drop for ProgressGroup<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let message = format!("Cancelled: {}", self.message);
            let _ = self.end(&message, End::Cancelled);
        }
    }
}
