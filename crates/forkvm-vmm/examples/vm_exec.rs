//! Boot a throwaway env from an image, run one shell command, print its
//! output, destroy the env. For manual checks and debugging.
//!
//! ```bash
//! cargo run -p forkvm-vmm --example vm_exec -- base 'python3 --version; git --version'
//! ```

use forkvm_vmm::{Ctx, Env, VmConfig};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (image, cmd) = match args.as_slice() {
        [_, image, cmd] => (image.as_str(), cmd.as_str()),
        _ => {
            eprintln!("usage: vm_exec <image> '<shell command>'");
            std::process::exit(2);
        }
    };
    let ctx = Ctx::from_env()?;
    let t = std::time::Instant::now();
    let env = Env::create(&ctx, image, &VmConfig::new(2, 512))?;
    eprintln!("[env {} booted in {:?}]", env.id, t.elapsed());
    let r = env.exec(&["sh", "-c", cmd], 120_000);
    env.destroy(&ctx)?;
    let r = r?;
    print!("{}", String::from_utf8_lossy(&r.stdout));
    eprint!("{}", String::from_utf8_lossy(&r.stderr));
    eprintln!("[exit code {:?}, signal {:?}, timed_out {}]", r.code, r.signal, r.timed_out);
    std::process::exit(r.code.unwrap_or(1));
}
