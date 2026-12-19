use bnet_proton::discover_runtimes;

fn main() {
    for runtime in discover_runtimes() {
        println!("{}\t{}", runtime.name, runtime.dir.display());
    }
}
