;; Each dprint instance runs on one thread. Keep the opaque Blood handle
;; between calls and expose the offset of the shared byte slice to its host.
(module
  (global $state (mut i64) (i64.const 0))
  (func (export "jolt_state_get") (result i64) (global.get $state))
  (func (export "jolt_state_set") (param i64) (global.set $state (local.get 0)))
  (func (export "jolt_state_ptr") (param i32) (result i32) (local.get 0)))
