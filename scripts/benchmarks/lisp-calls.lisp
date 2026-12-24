;;;; Callers of the functions of a Common Lisp system as SBCL records them while it compiles.
;;;; Usage: sbcl --noinform --non-interactive --load QUICKLISP/setup.lisp --load lisp-calls.lisp \
;;;;          ROOT SYSTEM CALLERS
;;;;   One line `name<TAB>file<TAB>offset` per top-level form that calls or expands the function
;;;;   `name`; the offset is where the form starts. `lisp-calls.py` finds the lines in the form.
;;;; Used by measure-lisp-oracle.sh.
(require :sb-introspect)

(defvar *arguments* (last sb-ext:*posix-argv* 3))
(defvar *root* (namestring (truename (concatenate 'string (string-right-trim "/" (first *arguments*)) "/"))))
(push (pathname *root*) asdf:*central-registry*)
(ql:quickload (second *arguments*) :silent t)
(asdf:load-system (second *arguments*) :force t)

(defun relative (pathname)
  (let ((name (and pathname (probe-file pathname) (namestring (truename pathname)))))
    (when (and name (> (length name) (length *root*)) (string= *root* name :end2 (length *root*)))
      (subseq name (length *root*)))))

(defvar *rows* (make-hash-table :test 'equal))
(defun note (name callers)
  (loop for (nil . source) in callers
        for file = (relative (sb-introspect:definition-source-pathname source))
        for offset = (sb-introspect:definition-source-character-offset source)
        when (and file offset)
          do (setf (gethash (format nil "~A~C~A~C~D" (string-downcase name) #\Tab file #\Tab offset) *rows*) t)))

(let ((seen (make-hash-table)))
  (dolist (package (list-all-packages))
    (do-symbols (symbol package)
      (unless (gethash symbol seen)
        (setf (gethash symbol seen) t)
        (when (and (fboundp symbol) (not (eq (symbol-package symbol) (find-package :common-lisp))))
          (ignore-errors (note symbol (sb-introspect:who-calls symbol)))
          (ignore-errors (note symbol (sb-introspect:who-macroexpands symbol))))))))

(with-open-file (out (third *arguments*) :direction :output :if-exists :supersede)
  (dolist (row (sort (loop for row being the hash-keys of *rows* collect row) #'string<))
    (write-line row out)))
