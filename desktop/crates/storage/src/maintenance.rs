//! Reclaiming space: free-page accounting and `VACUUM`.

use crate::{LocalStore, Result};

impl LocalStore {
    /// Space SQLite still reserves for rows that were deleted (watch history,
    /// search history). `VACUUM` only pays off once this is meaningful.
    pub fn reclaimable_bytes(&self) -> Result<i64> {
        let conn = self.conn()?;
        let free_pages: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(free_pages.saturating_mul(page_size))
    }
    /// Hands the free pages back to the filesystem. Start-up cost is one table
    /// rewrite, so callers gate it on [`Self::reclaimable_bytes`].
    pub fn vacuum(&self) -> Result<()> {
        let conn = self.conn()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }
}
