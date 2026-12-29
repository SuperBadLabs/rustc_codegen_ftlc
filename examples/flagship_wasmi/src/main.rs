use std::hint::black_box;
use std::time::Instant;
use wasmi::{Engine, Linker, Module, Store};

const WAT_KERNELS: &str = r#"
(module
  (memory (export "mem") 64)

  ;; 1. Recursive Fibonacci (call-frame & register-VM dispatch stress)
  (func $fib (export "fib") (param $n i32) (result i32)
    (if (result i32) (i32.le_s (local.get $n) (i32.const 1))
      (then (local.get $n))
      (else
        (i32.add
          (call $fib (i32.sub (local.get $n) (i32.const 1)))
          (call $fib (i32.sub (local.get $n) (i32.const 2)))
        )
      )
    )
  )

  ;; 2. Sieve of Eratosthenes up to N in WASM linear memory
  (func (export "sieve") (param $n i32) (result i32)
    (local $i i32)
    (local $j i32)
    (local $cnt i32)
    ;; zero flags [0..n]
    (local.set $i (i32.const 0))
    (loop $zero
      (i32.store8 (local.get $i) (i32.const 0))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $zero (i32.lt_u (local.get $i) (local.get $n)))
    )
    ;; mark composites
    (local.set $i (i32.const 2))
    (loop $outer
      (if (i32.le_u (i32.mul (local.get $i) (local.get $i)) (local.get $n))
        (then
          (if (i32.eqz (i32.load8_u (local.get $i)))
            (then
              (local.set $j (i32.mul (local.get $i) (local.get $i)))
              (loop $inner
                (i32.store8 (local.get $j) (i32.const 1))
                (local.set $j (i32.add (local.get $j) (local.get $i)))
                (br_if $inner (i32.lt_u (local.get $j) (local.get $n)))
              )
            )
          )
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $outer)
        )
      )
    )
    ;; count primes + checksum
    (local.set $i (i32.const 2))
    (local.set $cnt (i32.const 0))
    (loop $count
      (if (i32.eqz (i32.load8_u (local.get $i)))
        (then
          (local.set $cnt (i32.add (local.get $cnt) (i32.const 1)))
        )
      )
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $count (i32.lt_u (local.get $i) (local.get $n)))
    )
    (local.get $cnt)
  )

  ;; 3. Bitwise ChaCha-like ARX hash kernel over linear memory (rotl/xor/add stress)
  (func (export "arx_hash") (param $rounds i32) (result i64)
    (local $a i32) (local $b i32) (local $c i32) (local $d i32)
    (local $i i32)
    (local.set $a (i32.const 0x61707865))
    (local.set $b (i32.const 0x3320646e))
    (local.set $c (i32.const 0x79622d32))
    (local.set $d (i32.const 0x6b206574))
    (local.set $i (i32.const 0))
    (loop $lp
      (local.set $a (i32.add (local.get $a) (local.get $b)))
      (local.set $d (i32.rotl (i32.xor (local.get $d) (local.get $a)) (i32.const 16)))
      (local.set $c (i32.add (local.get $c) (local.get $d)))
      (local.set $b (i32.rotl (i32.xor (local.get $b) (local.get $c)) (i32.const 12)))
      (local.set $a (i32.add (local.get $a) (local.get $b)))
      (local.set $d (i32.rotl (i32.xor (local.get $d) (local.get $a)) (i32.const 8)))
      (local.set $c (i32.add (local.get $c) (local.get $d)))
      (local.set $b (i32.rotl (i32.xor (local.get $b) (local.get $c)) (i32.const 7)))
      (local.set $a (i32.xor (local.get $a) (local.get $i)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $lp (i32.lt_u (local.get $i) (local.get $rounds)))
    )
    (i64.or
      (i64.extend_i32_u (i32.xor (local.get $a) (local.get $c)))
      (i64.shl (i64.extend_i32_u (i32.xor (local.get $b) (local.get $d))) (i64.const 32))
    )
  )

  ;; 4. IEEE-754 f64 Mandelbrot + sqrt/floor/min/max FP stress
  (func (export "fp_mandel") (param $size i32) (result i64)
    (local $y i32) (local $x i32) (local $iter i32) (local $acc i64)
    (local $cr f64) (local $ci f64) (local $zr f64) (local $zi f64)
    (local $zr2 f64) (local $zi2 f64) (local $inv f64)
    (local.set $inv (f64.div (f64.const 2.0) (f64.convert_i32_s (local.get $size))))
    (local.set $acc (i64.const 0))
    (local.set $y (i32.const 0))
    (loop $yloop
      (local.set $ci (f64.sub (f64.mul (f64.convert_i32_s (local.get $y)) (local.get $inv)) (f64.const 1.0)))
      (local.set $x (i32.const 0))
      (loop $xloop
        (local.set $cr (f64.sub (f64.mul (f64.convert_i32_s (local.get $x)) (local.get $inv)) (f64.const 1.5)))
        (local.set $zr (f64.const 0.0))
        (local.set $zi (f64.const 0.0))
        (local.set $iter (i32.const 0))
        (block $done
          (loop $iloop
            (local.set $zr2 (f64.mul (local.get $zr) (local.get $zr)))
            (local.set $zi2 (f64.mul (local.get $zi) (local.get $zi)))
            (br_if $done (f64.gt (f64.add (local.get $zr2) (local.get $zi2)) (f64.const 4.0)))
            (local.set $zi (f64.add (f64.mul (f64.const 2.0) (f64.mul (local.get $zr) (local.get $zi))) (local.get $ci)))
            (local.set $zr (f64.add (f64.sub (local.get $zr2) (local.get $zi2)) (local.get $cr)))
            (local.set $iter (i32.add (local.get $iter) (i32.const 1)))
            (br_if $iloop (i32.lt_s (local.get $iter) (i32.const 64)))
          )
        )
        (local.set $acc (i64.add (local.get $acc) (i64.extend_i32_s (local.get $iter))))
        (local.set $x (i32.add (local.get $x) (i32.const 1)))
        (br_if $xloop (i32.lt_s (local.get $x) (local.get $size)))
      )
      (local.set $y (i32.add (local.get $y) (i32.const 1)))
      (br_if $yloop (i32.lt_s (local.get $y) (local.get $size)))
    )
    ;; Mix with IEEE-754 edge ops (sqrt, floor, ceil, trunc, nearest, min, max, copysign)
    (local.set $zr (f64.sqrt (f64.convert_i64_u (local.get $acc))))
    (local.set $zi (f64.min (f64.floor (local.get $zr)) (f64.ceil (local.get $zr))))
    (local.set $cr (f64.max (f64.trunc (local.get $zr)) (f64.nearest (local.get $zr))))
    (i64.xor (local.get $acc) (i64.trunc_f64_u (f64.add (local.get $zi) (local.get $cr))))
  )
)
"#;

fn main() {
    let wasm = wat::parse_str(WAT_KERNELS).expect("parse WAT");
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("compile WASM");
    let mut store = Store::new(&engine, ());
    let linker = Linker::new(&engine);
    let instance = linker
        .instantiate(&mut store, &module)
        .unwrap()
        .start(&mut store)
        .unwrap();

    let fib = instance.get_typed_func::<i32, i32>(&store, "fib").unwrap();
    let sieve = instance.get_typed_func::<i32, i32>(&store, "sieve").unwrap();
    let arx = instance.get_typed_func::<i32, i64>(&store, "arx_hash").unwrap();
    let mandel = instance.get_typed_func::<i32, i64>(&store, "fp_mandel").unwrap();

    let t0 = Instant::now();
    let r_fib = black_box(fib.call(&mut store, black_box(32)).unwrap());
    let ms_fib = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let r_sieve = black_box(sieve.call(&mut store, black_box(2_000_000)).unwrap());
    let ms_sieve = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let r_arx = black_box(arx.call(&mut store, black_box(5_000_000)).unwrap());
    let ms_arx = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    let r_mandel = black_box(mandel.call(&mut store, black_box(240)).unwrap());
    let ms_mandel = t3.elapsed().as_secs_f64() * 1000.0;

    println!(
        "WASMI_OK fib={}:{:.2}ms sieve={}:{:.2}ms arx={:#x}:{:.2}ms mandel={:#x}:{:.2}ms",
        r_fib, ms_fib, r_sieve, ms_sieve, r_arx as u64, ms_arx, r_mandel as u64, ms_mandel
    );
}
