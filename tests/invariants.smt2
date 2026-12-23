; Z3. Each query seeks a counterexample to one transition of the model.
; All Int timestamps are monotonic milliseconds. No machine arithmetic is assumed.
(set-logic ALL)
(set-option :timeout 5000)

; runtime::preview_due. A keep event cancels even an already overdue dismissal.
(declare-const entered Int)
(declare-const now Int)
(declare-const delay Int)
(declare-const keep Bool)
(define-fun elapsed ((t Int) (start Int)) Int (ite (> t start) (- t start) 0))
(define-fun tick ((last Int) (t Int) (retain Bool)) Int
  (ite retain (- 1) (ite (< last 0) t last)))
(define-fun due ((last Int) (t Int) (retain Bool)) Bool
  (and (not retain) (>= (elapsed t (tick last t retain)) delay)))
(push)
(assert (and (>= now 0) (>= delay 0)))
(assert (or (due entered now true)
            (not (= (due (tick entered now true) now false) (= delay 0)))
            (and (>= entered 0) (<= entered now)
                 (xor (due entered now false) (>= now (+ entered delay))))))
(check-sat)
(pop)

; transfer::Watch. -1 missing, 0 fresh, 1 stable once, 2..4 retry,
; 5 exhausted until the fingerprint changes, 255 settled until absent.
; obs models a present, identifiable file. Polling and completion are
; separate: a worker can complete even for a baseline or manually added file.
(declare-const ready Bool)
(declare-const same Bool)
(declare-const old Int)
(define-fun emit ((n Int) (s Bool)) Bool (and ready (<= 1 n 4) s))
(define-fun obs ((n Int) (s Bool)) Int
  (ite (or (not ready) (= n 255)) 255
    (ite (or (= n (- 1)) (not s)) 0
      (ite (= n 5) 5 (+ n 1)))))
; For one normalized name, src/dst say whether it matches each path.
; A verified move removes the source key, then settles the destination.
(declare-datatype WatchOutcome ((Moved) (Copied) (Tagged) (Restored) (Review) (Other)))
(define-fun completed ((n Int) (outcome WatchOutcome) (src Bool) (dst Bool)) Int
  (ite (= outcome Moved) (ite dst 255 (ite src (- 1) n))
    (ite (= outcome Restored) (ite dst 255 n)
      (ite (and src (or (= outcome Copied) (= outcome Tagged) (= outcome Review))) 255 n))))
(define-fun third-only ((n Int)) Bool
  (let ((first (obs n same)))
    (and (not (emit n same)) (not (emit first true))
         (emit (obs first true) true))))
(declare-const outcome WatchOutcome)
(declare-const src Bool)
(declare-const dst Bool)
(define-fun after () Int (completed old outcome src dst))
(push)
(assert (or (<= (- 1) old 5) (= old 255)))
(assert (or (and (not ready) (or (emit old same) (not (= (obs old same) 255))))
            (not (= (obs 255 same) 255)) (emit 255 same)
            (and (emit old same) (not (= (obs old same) (+ old 1))))
            (and ready (<= 1 old 4) (not (emit old true)))
            (and ready (or (emit 5 true) (not (= (obs 5 true) 5))))
            (and ready (< old 255) (not (= (obs old false) 0)))
            (and ready (not (third-only (- 1))))
            ; No absent poll is required before the same source name returns.
            (and ready (not (third-only (completed old Moved true false))))
            (and (= outcome Moved) src (not dst) (not (= after (- 1))))
            (and dst (or (= outcome Moved) (= outcome Restored)) (not (= after 255)))
            (and src (or (= outcome Copied) (= outcome Tagged) (= outcome Review))
                 (not (= after 255)))
            (and (not (= after old))
                 (or (= outcome Other) (and (not src) (not dst))
                     (and (= outcome Restored) (not dst))
                     (and (not src) (or (= outcome Copied) (= outcome Tagged) (= outcome Review)))))))
(check-sat)
(pop)

; organize::Row + Sheet::jobs + Batch::run. The only switch that can select
; a public row is explicit public selection. Reclassification invalidates a job.
(declare-const shared Bool)
(declare-const current-shared Bool)
(declare-const explicit-shared Bool)
(declare-const personal Bool)
(declare-const allowed Bool)
(declare-const previously-allowed Bool)
(declare-const stamp-same Bool)
(declare-const cancelled Bool)
(define-fun selected () Bool
  (and previously-allowed (ite shared explicit-shared personal)))
(define-fun transfer () Bool
  (and selected (not cancelled) allowed stamp-same (= shared current-shared)))
(push)
(assert transfer)
(assert (or (and current-shared (not explicit-shared)) cancelled
            (not previously-allowed) (not allowed) (not stamp-same)))
(check-sat)
(pop)

; search::Postings. If a byte window lies in a word and the word in the
; filename, the identical byte window must occur in the filename too.
; Model bytes as a sequence of 8-bit values, including all UTF-8 boundaries.
(declare-const a (Seq (_ BitVec 8)))
(declare-const b (Seq (_ BitVec 8)))
(declare-const c (Seq (_ BitVec 8)))
(declare-const d (Seq (_ BitVec 8)))
(declare-const gram (Seq (_ BitVec 8)))
(define-fun word () (Seq (_ BitVec 8)) (seq.++ b gram c))
(define-fun filename () (Seq (_ BitVec 8)) (seq.++ a word d))
(push)
(assert (or (= (seq.len gram) 1) (= (seq.len gram) 3)))
(assert (not (seq.contains filename gram)))
(check-sat)
(pop)

; Posting bucket inductive step for a particular location. Once the bucket
; overflows, all entries are considered via fallback. Repeated grams for the
; same location are consecutive in this bucket.
(declare-const cap Int)
(declare-const len Int)
(declare-const seen Bool)
(declare-const stored Bool)
(declare-const overflow Bool)
(declare-const duplicate Bool)
(declare-const incoming Bool)
(push)
(assert (and (> cap 0) (<= 0 len) (<= len cap)
             (=> seen (or stored overflow)) (=> duplicate stored)))
(define-fun full () Bool (or overflow (and (= cap len) (not duplicate))))
(define-fun saved () Bool (or stored (and incoming (not duplicate) (< len cap))))
(assert (and (or seen incoming) (not full) (not saved)))
(check-sat)
(pop)

; search::query. A lexicographic key including both indices is a total order.
; Model it by its ordinal. Once a heap is full, every retained rank is <=
; every discarded rank. Test that a replacement or refusal preserves this.
(declare-const worst Int)
(declare-const retained Int)
(declare-const discarded Int)
(declare-const candidate Int)
(push)
(assert (and (<= retained worst) (<= worst discarded)))
(define-fun rejected () Int (ite (< candidate worst) worst candidate))
(define-fun kept () Int (ite (< candidate worst) candidate worst))
(assert (or (> retained rejected) (> kept discarded) (> kept rejected)))
(check-sat)
(pop)

; public desktop paths as sequences of normalized components. Old rule:
; only equality counts as public. A strict descendant is a counterexample.
(declare-const root (Seq Int))
(declare-const suffix (Seq Int))
(define-fun userdir () (Seq Int) (seq.++ root suffix))
(push)
(assert (> (seq.len root) 0))
(assert (> (seq.len suffix) 0))
(assert (and (distinct root userdir) (seq.prefixof root userdir)))
(check-sat)
(pop)
; New rule: a child, at any depth including zero, cannot default to selected.
(push)
(assert (not (seq.prefixof root userdir)))
(check-sat)
(pop)
