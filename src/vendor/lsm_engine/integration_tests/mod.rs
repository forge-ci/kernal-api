//! The origin's integration tests.

mod batch;
mod batch_recovery;
mod blob_kv_simple;
mod bounded_journal_recovery;
mod clear_dirty_read;
mod compaction_filter;
mod db_lock;
mod db_open;
mod fifo_dirty_read;
mod ingest_recovery;
mod journal_large_value;
mod keyspace_clear;
mod keyspace_iter_lifetime;
mod keyspace_recover;
mod keyspace_snapshot;
mod memtable_recover;
mod prefix_complex;
mod recovery_journal_mac;
mod recovery_journal_missing;
mod recovery_keyspaces_mac;
mod seqno_recovery;
mod tx_ryow;
mod tx_ryow_snapshot;
mod write_buffer_size;
mod write_during_read;
mod write_tx;
