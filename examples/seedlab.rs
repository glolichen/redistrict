// Development tool: success rate and time of each starting-plan stage on
// its own, and of the whole builder.
//   seedlab GRAPH.rdg DISTRICTS TOLERANCE [PLANS]
use redistrict::graph::Graph;
use redistrict::moves::Mover;
use redistrict::rng::Rng;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let g = Graph::from_bytes(&std::fs::read(&a[1]).unwrap()).unwrap();
    let k: usize = a[2].parse().unwrap();
    let tol: f64 = a[3].parse().unwrap();
    let n: u64 = a.get(4).map_or(12, |x| x.parse().unwrap());
    let mut mover = Mover::new(&g);
    let (mut ok_s, mut ok_t, mut ok_all, mut t_s, mut t_t, mut t_all, mut w_all) =
        (0, 0, 0, 0.0, 0.0, 0.0, 0u64);
    for s in 0..n {
        let mut rng = Rng::new(100 + s, 0);
        let t = Instant::now();
        ok_s += mover.seed_sturdy(&g, k, tol, 0.0, &mut rng).is_some() as u32;
        t_s += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let mut loose = tol * 2.0;
        let plan = loop {
            if loose > 0.5 {
                break None;
            }
            if let Some(p) = mover.seed_sturdy(&g, k, loose, 0.0, &mut rng) {
                break Some(p);
            }
            loose *= 2.0;
        };
        if let Some(p) = plan {
            ok_t += mover.tighten(&g, p, tol, 0.0, &mut rng).is_ok() as u32;
        }
        t_t += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let w = mover.work();
        ok_all += mover
            .seed(&g, k, tol, 0.0, &mut Rng::new(200 + s, 0))
            .is_ok() as u32;
        t_all += t.elapsed().as_secs_f64();
        w_all += mover.work() - w;
    }
    let n = n as f64;
    println!(
        "halving {ok_s} ({:.2}s) | tighten {ok_t} ({:.2}s) | whole builder {ok_all} ({:.1}s, {:.0}M work, {:.0}M/s)",
        t_s / n,
        t_t / n,
        t_all / n,
        w_all as f64 / n / 1e6,
        w_all as f64 / t_all / 1e6
    );
}
