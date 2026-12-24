#[cfg(test)]
thread_local! {
    pub(crate) static CANCEL_AFTER_COLUMN_CREATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static CANCEL_AFTER_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static CANCEL_AFTER_GENERATION_STAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SELECTED_HIDDEN_ROW_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
