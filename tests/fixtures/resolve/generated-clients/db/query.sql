-- name: GetBook :one
SELECT id FROM books
WHERE isbn = $1;

/* name: AddBook :exec */
INSERT INTO books (isbn) VALUES ($1);

SELECT 1;
