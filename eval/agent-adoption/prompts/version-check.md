Use a database-style optimistic check: compare the sent version with the stored one and apply the write atomically.
(The store is in memory here, so this stands in for `SELECT ... FOR UPDATE` or `UPDATE ... WHERE version = ?`.)
Do not add any other service or package.
