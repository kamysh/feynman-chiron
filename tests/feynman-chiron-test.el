;;; feynman-chiron-test.el --- ERT tests for feynman-chiron.el -*- lexical-binding: t; -*-

(require 'ert)
(require 'cl-lib)
(require 'feynman-chiron)

(defmacro with-two-temp-buffers (b1 b2 &rest body)
  "Evaluate BODY with B1 and B2 bound to fresh temp buffers, cleaned up after."
  (declare (indent 2))
  `(let ((,b1 (generate-new-buffer "fctest-1"))
         (,b2 (generate-new-buffer "fctest-2")))
     (unwind-protect
         (progn ,@body)
       (kill-buffer ,b1)
       (kill-buffer ,b2))))

(ert-deftest test-backend-process-is-buffer-local ()
  "feynman-chiron-backend-process must be buffer-local so each org file
gets its own backend process reference."
  (with-two-temp-buffers b1 b2
    (with-current-buffer b1 (setq feynman-chiron-backend-process 'proc-a))
    (with-current-buffer b2 (setq feynman-chiron-backend-process 'proc-b))
    (should (eq (buffer-local-value 'feynman-chiron-backend-process b1) 'proc-a))
    (should (eq (buffer-local-value 'feynman-chiron-backend-process b2) 'proc-b))))

(ert-deftest rhumbline-starts-without-provider-credentials ()
  (with-temp-buffer
    (let ((feynman-chiron-provider 'rhumbline)
          (feynman-chiron-database-url "postgresql://localhost/test")
          (feynman-chiron-learning-schema "test")
          (feynman-chiron-endpoint-url "https://example.invalid")
          (process-environment (copy-sequence process-environment))
          (secrets '("CHIRON_API_KEY" "ANTHROPIC_API_KEY" "OPENAI_API_KEY"
                     "CHIRON_ENDPOINT_URL")))
      (dolist (name secrets) (setenv name "unused"))
      (setenv "RHUMBLINE_SOCKET" "/example/agent.sock")
      (cl-letf (((symbol-function 'feynman-chiron--find-binary) (lambda (_) "chiron-rs"))
                ((symbol-function 'feynman-chiron--resolve-key)
                 (lambda (&rest _) (ert-fail "Unexpected key lookup")))
                ((symbol-function 'make-process)
                 (lambda (&rest _)
                   (should (equal (getenv "CHIRON_PROVIDER") "rhumbline"))
                   (should (equal (getenv "RHUMBLINE_SOCKET") "/example/agent.sock"))
                   (dolist (name secrets) (should-not (getenv name)))
                   (throw 'started t))))
        (should (catch 'started (feynman-chiron--start-backend) nil)))
      (dolist (name secrets) (should (equal (getenv name) "unused"))))))

;;; feynman-chiron-test.el ends here
