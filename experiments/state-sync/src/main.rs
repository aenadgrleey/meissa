use anyhow::Result;
use state_sync_spike::{scenario, sync::Concept};

fn main() -> Result<()> {
    let scenarios = scenario::all();
    for (content, deflate) in [(true, false), (false, false), (true, true), (false, true)] {
        let what = if content {
            "with messages"
        } else {
            "references"
        };
        let how = if deflate { "deflated" } else { "plain JSON" };
        println!("\n{what}, {how}: bytes / frames / waits");
        print!("{:<12}", "");
        for scenario in &scenarios {
            print!("{:>22}", scenario.name);
        }
        println!();
        for concept in Concept::ALL {
            print!("{:<12}", format!("{concept:?}"));
            for scenario in &scenarios {
                let cost = scenario::run(scenario, concept, content, deflate)?;
                let cell = format!("{} / {} / {}", cost.bytes, cost.frames, cost.waits);
                print!("{cell:>22}");
            }
            println!();
        }
    }
    Ok(())
}
