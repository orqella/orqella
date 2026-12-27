use anyhow::{Result, ensure};
use orqella_rendezvous::{Register, api};
use tokio::time::{Duration, Instant, sleep, timeout};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let use_update = args.get(1).is_none_or(|v| v != "put");
    let count = args.get(2).map_or(Ok(20), |s| s.parse::<u64>())?;
    let pause = args.get(3).map_or(Ok(250), |s| s.parse::<u64>())?;
    let (mut a, mut b) = (api(7511).await?, api(7512).await?);
    let register = Register::new()?;
    register
        .publish(&mut a, register.seal(0, b"placeholder")?, false)
        .await?;
    let (seq, data) = register.read(&mut b, true).await?;
    ensure!(seq == 0 && data == b"placeholder");
    println!("ML-DSA-65 contract accepted. update={use_update}, pause={pause} ms");
    let mut delivered = 0;
    let mut reads = 0;
    for seq in 1..=count {
        sleep(Duration::from_millis(pause)).await;
        let before = Instant::now();
        let data = rand::random::<[u8; 32]>().repeat(24);
        register
            .publish(&mut a, register.seal(seq, &data)?, use_update)
            .await?;
        let notice = timeout(Duration::from_secs(2), async {
            loop {
                let (n, value) = register.changed(&mut b).await?;
                if n < seq {
                    continue;
                }
                ensure!(n == seq && data == value);
                return Ok::<_, anyhow::Error>(());
            }
        })
        .await;
        match notice {
            Ok(v) => {
                v?;
                delivered += 1;
            }
            Err(_) => {
                let remote = register.read(&mut api(7512).await?, false).await?.0;
                let local = register.read(&mut api(7511).await?, false).await?.0;
                let cold = register
                    .read(&mut api(7513).await?, false)
                    .await
                    .map(|v| v.0);
                println!("missing #{seq} writer={local} receiver={remote} third={cold:?}");
                if remote == seq {
                    reads += 1;
                }
                if seq - delivered - reads >= 2 {
                    break;
                }
            }
        }
        if seq <= 3 || seq % 10 == 0 {
            println!("#{seq}: {} ms", before.elapsed().as_millis());
        }
    }
    println!("current notifications={delivered}/{count}, GET recovered={reads}");
    ensure!(delivered == count, "incomplete notification series");
    Ok(())
}
