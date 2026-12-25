(in-package :shop)

(hunchentoot:define-easy-handler (show-order :uri "/orders") (id)
  (load-order id))

(defun load-order (id) id)
