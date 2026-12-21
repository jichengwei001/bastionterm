//! The connection tester shares login and host-key checks with a real session.
//! It never creates a channel or a Hub entry, even for an already connected target.
use super::*;

pub(super) async fn authenticate(handle: &mut client::Handle<HostKey>, p: &Profile) -> Result<()> {
    let auth = if p.key_path.is_empty() {
        handle.authenticate_password(&p.user, &p.password).await?
    } else {
        let credentials = p.clone();
        let key = tokio::task::spawn_blocking(move || credentials.read_key()).await??;
        let hash = if key.algorithm().is_rsa() {
            handle.best_supported_rsa_hash().await?.flatten()
        } else {
            None
        };
        let identity = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        handle.authenticate_publickey(&p.user, identity).await?
    };
    if let client::AuthResult::Failure {
        remaining_methods,
        partial_success,
    } = auth
    {
        ensure!(
            p.key_path.is_empty(),
            "SSH 公钥认证失败，请检查账号和服务器上的授权公钥"
        );
        use client::KeyboardInteractiveAuthResponse as Interactive;
        use russh::MethodKind;
        ensure!(
            !partial_success
                && !remaining_methods.contains(&MethodKind::Password)
                && remaining_methods.contains(&MethodKind::KeyboardInteractive),
            "SSH 登录失败"
        );
        let mut challenge = handle
            .authenticate_keyboard_interactive_start(&p.user, None)
            .await?;
        let mut sent = false;
        loop {
            match challenge {
                Interactive::Success => break,
                Interactive::InfoRequest { prompts, .. } if prompts.is_empty() => {
                    challenge = handle
                        .authenticate_keyboard_interactive_respond(vec![])
                        .await?;
                }
                Interactive::InfoRequest { prompts, .. }
                    if !sent && prompts.len() == 1 && !prompts[0].echo =>
                {
                    sent = true;
                    challenge = handle
                        .authenticate_keyboard_interactive_respond(vec![p.password.clone()])
                        .await?;
                }
                _ => bail!("SSH 登录失败或需要额外的认证步骤"),
            }
        }
    }
    Ok(())
}

impl Hub {
    pub fn probe(&self, a: &Value) -> Result<Value> {
        let p = if let Some(id) = a["profile_id"].as_str().filter(|id| !id.is_empty()) {
            // A saved credential is only ever used with the persisted target.
            ensure!(
                a.get("password").is_none_or(Value::is_string),
                "密码格式无效"
            );
            let password = a["password"].as_str().unwrap_or_default();
            ensure!(password.len() <= 4096, "密码长度超过限制");
            let saved =
                crate::store::find_profile(&self.dir, id, password)?.context("连接配置不存在")?;
            if ["host", "port", "user", "key_path"]
                .iter()
                .any(|k| a.get(k).is_some())
            {
                let displayed = crate::store::parse(a)?;
                ensure!(
                    saved.host == displayed.host
                        && saved.user == displayed.user
                        && saved.port == displayed.port
                        && saved.key_path == displayed.key_path,
                    "连接配置已更新，请重新选择主机再测试"
                );
            }
            saved
        } else {
            crate::store::parse(a)?
        };
        let started = Instant::now();
        let mut result = json!({"ok":false});
        let mut stage = "网络与端口";
        let run = async {
            let stream = tokio::net::TcpStream::connect((p.host.as_str(), p.port))
                .await
                .context("请核对地址、端口和网络连接")?;
            result["network_ms"] = json!(started.elapsed().as_millis());
            stage = "SSH 握手";
            let now = Instant::now();
            let mut handle = client::connect_stream(
                Arc::new(client::Config::default()),
                stream,
                HostKey {
                    host: p.host.clone(),
                    port: p.port,
                    file: self.dir.join("known_hosts"),
                },
            )
            .await?;
            result["ssh_ms"] = json!(now.elapsed().as_millis());
            stage = "认证";
            ensure!(
                !p.password.is_empty() || !p.key_path.is_empty(),
                "请填写密码或选择私钥"
            );
            let now = Instant::now();
            let auth = authenticate(&mut handle, &p).await;
            result["auth_ms"] = json!(now.elapsed().as_millis());
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "")
                .await;
            auth
        };
        let outcome = self
            .rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(20), run).await });
        let message = match outcome {
            Ok(Ok(())) => {
                result["ok"] = json!(true);
                "认证成功".to_owned()
            }
            Ok(Err(e)) => format!("{stage}失败 · {e}"),
            Err(_) => format!("{stage}超时"),
        };
        result["total_ms"] = json!(started.elapsed().as_millis());
        let timings = [
            ("network_ms", "网络"),
            ("ssh_ms", "握手"),
            ("auth_ms", "认证"),
            ("total_ms", "共"),
        ]
        .into_iter()
        .filter_map(|(key, label)| result[key].as_u64().map(|ms| format!("{label} {ms} ms")))
        .collect::<Vec<_>>()
        .join(" · ");
        result["message"] = json!(format!("{message} · {timings}"));
        Ok(result)
    }
}
