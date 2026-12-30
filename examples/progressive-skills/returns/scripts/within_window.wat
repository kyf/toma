(module
  ;; The unsigned comparison also rejects negative signed values.
  (func (export "run") (param i32) (result i32)
    local.get 0
    i32.const 7
    i32.le_u))
