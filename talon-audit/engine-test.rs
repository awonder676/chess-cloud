#[cfg(test)]
mod talon_audit {
    use super::*;

    #[tokio::test]
    async fn missing_bestmove_recovers() {
        let script = std::env::current_dir().unwrap().join("missing.ps1");
        std::fs::write(&script, r#"
while ($null -ne ($line = [Console]::ReadLine())) {
    if ($line -eq 'uci') { 'uciok' }
    if ($line -eq 'isready') { 'readyok' }
    if ($line -like 'go*') { 'info depth 15 score cp 37 nodes 3000 pv e2e4' }
    if ($line -eq 'quit') { break }
    [Console]::Out.Flush()
}
"#).unwrap();
        let (tx, mut rx) = broadcast::channel(64);
        let engine = UciEngine::new_lazy(EngineLaunchConfig {
            id: EngineId::Stockfish, binary: "powershell.exe".into(),
            args: vec!["-NoProfile".into(), "-ExecutionPolicy".into(), "Bypass".into(),
                       "-File".into(), script.to_string_lossy().into_owned()],
            init_options: vec![],
        }, tx).with_timeouts(Duration::from_secs(8), Duration::from_millis(150));
        for id in [101, 102, 103] {
            let result = engine.start_analysis(Some("startpos"), &[], 1, None, None, Some(id)).await;
            if result.is_err() && id == 102 { continue; }
            result.unwrap();
            let observed = tokio::time::timeout(Duration::from_secs(3), async {
                while let Ok(event) = rx.recv().await {
                    if let BridgeEvent::EngineInfo { search_id: Some(sid), .. } = event {
                        if sid == id { return true; }
                    }
                }
                false
            }).await.unwrap_or(false);
            if !observed {
                engine.unload().await;
                panic!("search {id} gave no output after a missing bestmove");
            }
        }
        engine.unload().await;
    }
}
