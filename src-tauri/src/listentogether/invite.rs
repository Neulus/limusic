pub fn make(server: &str, code: &str) -> String {
    if server.is_empty() {
        return code.to_owned();
    }
    let address = server.strip_prefix("wss://").unwrap_or(server);
    let address = match address.split_once('/') {
        Some((host, "ws")) => host,
        Some(_) | None => address,
    };
    format!("{code}@{address}")
}

pub fn deep_link(server: &str, code: &str) -> String {
    format!("limusic://listen/{}", urlencoding::encode(&make(server, code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_link_carries_the_room_and_its_server() {
        assert_eq!(deep_link("", "K7QX2M"), "limusic://listen/K7QX2M");
        assert_eq!(
            deep_link("wss://sync.example.com/ws", "K7QX2M"),
            "limusic://listen/K7QX2M%40sync.example.com"
        );
        assert_eq!(
            deep_link("ws://127.0.0.1:8080/ws", "K7QX2M"),
            "limusic://listen/K7QX2M%40ws%3A%2F%2F127.0.0.1%3A8080%2Fws"
        );
    }
}
