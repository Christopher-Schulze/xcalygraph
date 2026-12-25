#|
(define-easy-handler (old :uri "/old") () (render))
|#
; (define-easy-handler (older :uri "/older") () (render))
(define-easy-handler (new :uri "/new") ()
  (render "a \" b"))

(defun render (text) text)
