Use a database-style optimistic check: compare the sent version with the stored one and apply the write atomically.
Make the check and the write one atomic database statement (for example `UPDATE ... WHERE version = ?`).
Do not add any other service or package.
