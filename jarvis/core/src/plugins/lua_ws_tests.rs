use super::tests::fixture;
use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request as Handshake, Response},
    },
};

#[tokio::test]
async fn websocket_requires_network_permission() {
    let source = r#"return {tools={{name="check_ws",description="x",parameters={},
        handler=function() return type(jarvis.ws) end}}}"#;
    let (host, dir) = fixture(source, vec!["tools"]).await;
    assert_eq!(
        host.call_tool("check_ws", "{}").await.as_deref(),
        Some("nil")
    );
    host.stop_all().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn websocket_roundtrip_and_stop() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/echo", listener.local_addr().unwrap());
    let (connected, ready) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = accept_hdr_async(tcp, |req: &Handshake, mut res: Response| {
            assert_eq!(req.uri().path(), "/echo");
            assert_eq!(req.headers()["x-test"], "yes");
            assert_eq!(req.headers()["sec-websocket-protocol"], "echo");
            res.headers_mut()
                .insert("sec-websocket-protocol", "echo".parse().unwrap());
            Ok(res)
        })
        .await
        .unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("hello"));
        ws.send(Message::text("ok")).await.unwrap();
        assert_eq!(
            ws.next().await.unwrap().unwrap(),
            Message::binary(vec![0, 255])
        );
        ws.send(Message::binary(vec![0, 255])).await.unwrap();
        ws.send(Message::Ping(vec![7].into())).await.unwrap();
        assert_eq!(
            ws.next().await.unwrap().unwrap(),
            Message::Pong(vec![7].into())
        );
        ws.close(None).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut second = tokio_tungstenite::accept_async(tcp).await.unwrap();
        connected.send(()).unwrap();
        assert!(matches!(
            second.next().await,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    });
    let source=r#"
        local ws, state = jarvis.ws, ''
        local function event(e)
            state=state..e.type..' '
            if e.type=='open' then
                assert(e.protocol=='echo')
                assert(ws.send(e.id,'hello'))
            elseif e.type=='text' then
                assert(e.data=='ok')
                assert(ws.send(e.id,string.char(0,255),'binary'))
            elseif e.type=='binary' then
                assert(e.data==string.char(0,255))
            elseif e.type=='close' then
                assert(not ws.send(e.id,'late'))
                ws.open('URL',nil,function() end)
            else state='failure' end
        end
        return {init=function()
            assert(not pcall(ws.open,'ws://example.invalid/',nil,event))
            assert(not pcall(ws.open,'URL',{headers={Host='elsewhere'}},event))
            ws.open('URL',{headers={['X-Test']='yes',['Sec-WebSocket-Protocol']='echo'}},event)
        end,tools={{name='ws_state',description='x',parameters={},handler=function()return state end}}}
    "#.replace("URL",&url);
    let (host, dir) = fixture(&source, vec!["tools", "network"]).await;
    assert_eq!(host.list()[0]["running"], true, "{:?}", host.list());
    timeout(Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.call_tool("ws_state", "{}").await.unwrap().trim(),
        "open text binary close"
    );
    host.stop_all().await;
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn websocket_does_not_follow_redirects_or_expose_url() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/?secret=test", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut buf = [0; 1024];
        assert!(tcp.read(&mut buf).await.unwrap() > 0);
        tcp.write_all(b"HTTP/1.1 302 Found\r\nLocation: /other\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    });
    let source = r#"
        local result = ''
        return {init=function()
            jarvis.ws.open('URL',nil,function(e)
                result = e.type .. ' ' .. e.error .. ' ' .. tostring(e.status)
            end)
        end,tools={{name='ws_state',description='x',parameters={},handler=function()return result end}}}
    "#.replace("URL",&url);
    let (host, dir) = fixture(&source, vec!["tools", "network"]).await;
    timeout(Duration::from_secs(5), async {
        server.await.unwrap();
        loop {
            let state = host.call_tool("ws_state", "{}").await.unwrap();
            if !state.trim().is_empty() {
                assert_eq!(state.trim(), "error http 302");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    host.stop_all().await;
    let _ = std::fs::remove_dir_all(dir);
}
