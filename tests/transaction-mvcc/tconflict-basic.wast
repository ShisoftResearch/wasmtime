(assert_return (invoke "get_tid") (i32.const 0))
(assert_return (tinvoke "tget_tid") (i32.const 10001))
(assert_return (invoke "call_tget_tid") (i32.const 10002))

(assert_return (invoke "get_next_lo_tid") (i32.const 1))
(assert_return (invoke "abort_txn" (i32.const 1)) (i32.const 0))
(assert_return (tinvoke "tget_next_lo_tid") (i32.const 2))
(assert_return (invoke "abort_txn" (i32.const 2)) (i32.const 0))
(assert_return (invoke "get_next_hi_tid") (i32.const 100001))
(assert_return (invoke "abort_txn" (i32.const 100001)) (i32.const 0))
(assert_return (tinvoke "tget_next_hi_tid") (i32.const 100002))
(assert_return (invoke "abort_txn" (i32.const 100002)) (i32.const 0))

(assert_return (tinvoke "trun_identity_as_tid_i32" (i32.const 0) (i32.const 2)) (i32.const 0) (i32.const 2))
(assert_return (tinvoke "trun_identity_as_tid_i32" (i32.const 1) (i32.const 2)) (i32.const 0) (i32.const 2))

(assert_return (tinvoke "trun_tglobal_get_as_tid" (i32.const 0)) (i32.const 0) (i32.const 10) (i32.const 0))
(assert_return (tinvoke "trun_tglobal_get_as_tid" (i32.const 1)) (i32.const 0) (i32.const 10) (i32.const 0))

(assert_return (tinvoke "trun_tglobal_set_as_tid" (i32.const 1) (i32.const 100) (i32.const 0))
               (i32.const 0) (i32.const 0) (i32.const 10))
(assert_return (tinvoke "trun_tglobal_set_as_tid" (i32.const 0) (i32.const 100) (i32.const 0))
               (i32.const 0) (i32.const 0) (i32.const 10))
(assert_return (tinvoke "trun_tglobal_set_as_tid" (i32.const 1) (i32.const 100) (i32.const 1))
               (i32.const 0) (i32.const 0) (i32.const 10))
(assert_return (tinvoke "trun_tglobal_get_as_tid" (i32.const 1))
               (i32.const 0) (i32.const 100) (i32.const 0))
(assert_return (tinvoke "trun_tglobal_set_as_tid" (i32.const 0) (i32.const 200) (i32.const 1))
               (i32.const 0) (i32.const 0) (i32.const 100))
(assert_return (tinvoke "trun_tglobal_get_as_tid" (i32.const 0))
               (i32.const 0) (i32.const 200) (i32.const 0))

;; conflict test, same tglobal, write/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 101)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 201)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 101) (i32.const 0) (i32.const 2)
               (i32.const 201) (i32.const 0) (i32.const 0)
               (i32.const 200) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 101)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 201)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 101) (i32.const 0) (i32.const 2)
               (i32.const 201) (i32.const 0) (i32.const 0)
               (i32.const 201) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 102)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 202)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 102) (i32.const 0) (i32.const 0)
               (i32.const  -1) (i32.const 1) (i32.const 2)
               (i32.const 102) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 103)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 203)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const  -1) (i32.const 1) (i32.const 2)
               (i32.const 103) (i32.const 0))


;; conflict test, same tglobal, read/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 204)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 204) (i32.const 0) (i32.const 0)
               (i32.const 103) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 205)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 205) (i32.const 0) (i32.const 0)
               (i32.const 205) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 206)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 205) (i32.const 0) (i32.const 0)
               (i32.const 206) (i32.const 0) (i32.const 0)
               (i32.const 205) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 207)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 205) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0))


;; conflict test, same tglobal, write/read

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 208)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 208) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 208) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 209)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 209) (i32.const 0) (i32.const 0)
               (i32.const 208) (i32.const 0) (i32.const 0)
               (i32.const 209) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 210)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 210) (i32.const 0) (i32.const 0)
               (i32.const 209) (i32.const 0) (i32.const 0)
               (i32.const 210) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 211)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const   0)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 210) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0))


;; conflict test, same tglobal, read/read (i.e., no conflicts)

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; global_get
                 (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 211) (i32.const 0))

;; conflict test, diff tglobals, write/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 101)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 201)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 101) (i32.const 0) (i32.const 0)
               (i32.const 201) (i32.const 0) (i32.const 0)
               (i32.const 121) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 101)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 201)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 101) (i32.const 0) (i32.const 0)
               (i32.const 201) (i32.const 0) (i32.const 0)
               (i32.const 302) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 102)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 202)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 102) (i32.const 0) (i32.const 0)
               (i32.const 202) (i32.const 0) (i32.const 0)
               (i32.const 303) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 103)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 203)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 203) (i32.const 0) (i32.const 0)
               (i32.const 306) (i32.const 0))


;; conflict test, diff tglobals, read/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 204)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 204) (i32.const 0) (i32.const 0)
               (i32.const 306) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 205)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 205) (i32.const 0) (i32.const 0)
               (i32.const 308) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 206)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 206) (i32.const 0) (i32.const 0)
               (i32.const 308) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const   0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 1) (i32.const 0) (i32.const 207)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 103) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 310) (i32.const 0))


;; conflict test, diff tglobals, write/read

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 208)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const   0)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 208) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 415) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 209)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const   0)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 209) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 416) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 210)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const   0)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 210) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 417) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_set_generic
                 (i32.const 4) (i32.const 0) (i32.const 0) (i32.const 211)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const   0)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 418) (i32.const 0))


;; conflict test, diff tglobals, read/read (i.e., no conflicts)

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 418) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 418) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 418) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 1) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; global_get_generic
                 (i32.const 3) (i32.const 0) (i32.const 2) (i32.const 0) )
               (i32.const 211) (i32.const 0) (i32.const 0)
               (i32.const 207) (i32.const 0) (i32.const 0)
               (i32.const 418) (i32.const 0))

;; Interleaved access to different tglobals in concurrent transactions
;; First transaction reads from $tg and writes to $tg2
;; Second transaction reads from $tg2 and writes to $tg

(assert_return (tinvoke "tset_tglobal_both" (i32.const 100) (i32.const 300)))
(assert_return (invoke "general_conflict_test" (i32.const 0)
               ;; Read from $tg2, write to $tg
               (i32.const 5) (i32.const 0) (i32.const 0) (i32.const 0)
               ;; Read from $tg, write to $tg2
               (i32.const 5) (i32.const 1) (i32.const 0) (i32.const 0)
               (i32.const 1)
               ;; Final read from $tg to check final value
               (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 300) (i32.const 0) (i32.const 0)
               (i32.const 100) (i32.const 0) (i32.const 1)
               (i32.const 300) (i32.const 0))
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed

(assert_return (tinvoke "tset_tglobal_both" (i32.const 100) (i32.const 300)))
(assert_return (invoke "general_conflict_test" (i32.const 1)
               ;; Read from $tg2, write to $tg
               (i32.const 5) (i32.const 0) (i32.const 0) (i32.const 0)
               ;; Read from $tg, write to $tg2
               (i32.const 5) (i32.const 1) (i32.const 0) (i32.const 0)
               (i32.const 1)
               ;; Final read from $tg to check final value
               (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 300) (i32.const 0) (i32.const 0)
               (i32.const 100) (i32.const 0) (i32.const 1)
               (i32.const 300) (i32.const 0))

(assert_return (tinvoke "tset_tglobal_both" (i32.const 100) (i32.const 300)))
(assert_return (invoke "general_conflict_test" (i32.const 1)
               ;; Read from $tg2, write to $tg
               (i32.const 5) (i32.const 0) (i32.const 0) (i32.const 0)
               ;; Read from $tg, write to $tg2
               (i32.const 5) (i32.const 1) (i32.const 0) (i32.const 0)
               (i32.const 1)
               ;; Final read from $tg to check final value
               (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 300) (i32.const 0) (i32.const 0)
               (i32.const 100) (i32.const 0) (i32.const 1)
               (i32.const 300) (i32.const 0))

(assert_return (tinvoke "tset_tglobal_both" (i32.const 100) (i32.const 300)))
(assert_return (invoke "general_conflict_test" (i32.const 1)
               ;; Read from $tg2, write to $tg
               (i32.const 5) (i32.const 0) (i32.const 0) (i32.const 0)
               ;; Read from $tg, write to $tg2
               (i32.const 5) (i32.const 1) (i32.const 0) (i32.const 0)
               (i32.const 0)
               ;; Final read from $tg to check final value
               (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 300) (i32.const 0) (i32.const 0)
               (i32.const 100) (i32.const 0) (i32.const 0)
               (i32.const 300) (i32.const 0))

(assert_return (tinvoke "tset_tglobal_both" (i32.const 100) (i32.const 300)))
(assert_return (invoke "general_conflict_test" (i32.const 1)
               ;; Read from $tg2, write to $tg
               (i32.const 5) (i32.const 0) (i32.const 0) (i32.const 0)
               ;; Read from $tg, write to $tg2
               (i32.const 5) (i32.const 1) (i32.const 0) (i32.const 0)
               (i32.const 0)
               ;; Final read from $tg to check final value
               (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 300) (i32.const 0) (i32.const 0)
               (i32.const 100) (i32.const 0) (i32.const 0)
               (i32.const 300) (i32.const 0))

;; ==============================================================================
;; TStructs tests
;; ==============================================================================
;;
;; conflict test, same tstruct, read/read (i.e., no conflicts)

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))

;; conflict test, same tstruct, read/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))

;; conflict test, same tstruct, write/read

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))

;; conflict test, same tstruct, write/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0)) ;; ?
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 12) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tstruct_write
                 (i32.const 7) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; tstruct_read
                 (i32.const 6) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))



;; ==============================================================================
;; TArray tests
;; ==============================================================================
;;
;; conflict test, same tarray, read/read (i.e., no conflicts)

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))

;; conflict test, same tarray, read/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))

;; conflict test, same tarray, write/read

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))

;; conflict test, same tarray, write/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0)) ;; ?
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 12) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; tarray_write
                 (i32.const 9) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; tarray_read
                 (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))


;; Mix array and struct and make sure they don't conflict
(tinvoke "tset_tstruct_tarray_both" (i32.const 10) (i32.const 20))
;; ==============================================================================
;; TArray and TStruct tests
;; ==============================================================================
;;
;; conflict test, read/read (i.e., no conflicts)

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))


;; conflict test, same tarray, read/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 10) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 10) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0))

;; conflict test, same tarray, write/read

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; tarray_read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 11)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0))

;; conflict test, same tarray, write/write

;; args are: fst get lo tid, fn idx for fst, start addr for fst, len for fst, value for fst,
;;                           fn idx for snd, start addr for snd, len for snd, value for snd, commit snd
;;                           fn idx for lst, start addr for lst, len for lst, value for lst
;; results are: fst retval, fst update code, fst c/a code,
;;              snd retval, snd update code, snd c/a code,
;;              lst retval, lst failed
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 0) (i32.const 0)) ;; ?
(assert_return (invoke "general_conflict_test" (i32.const 0)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 2)
               (i32.const 12) (i32.const 0) (i32.const 0)
               (i32.const 12) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 0)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))
(assert_return (invoke "general_conflict_test" (i32.const 1)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 11)
                 ;; write
                 (i32.const 11) (i32.const 0) (i32.const 0) (i32.const 12)
                 (i32.const 1)
                 ;; read
                 (i32.const 10) (i32.const 0) (i32.const 0) (i32.const 0) )
               (i32.const 11) (i32.const 0) (i32.const 0)
               (i32.const -1) (i32.const 1) (i32.const 2)
               (i32.const 11) (i32.const 0))

;; TTable and TMemory
;; Different sizes against each other, see if they overlap or don't overlap

;;     |------------------|
;; |              |            | 64 = granule size (subject to change)
;;            |--| |-|
;;                ^ The boundary = max(16, granule size) ;; 16 = size of v128
;;                  |--| |--|
;;                      ^ The boundary from above + 1/2 granule size

;; (tmemory min_pages max_pages)
;;
