// SPDX-License-Identifier: GPL-3.0-only
//! Optional password, for use from other computers. Off unless a password is set.

use crate::Shared;
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::{collections::HashSet, sync::Mutex, time::Duration};

const COOKIE: &str = "fusionstitch";
/// Oldest logins are dropped beyond this, so that they can't pile up.
const MOST_LOGINS: usize = 1000;

pub struct Login {
    password: String,
    /// Tokens of browsers that have logged in. Gone when the program ends.
    tokens: Mutex<HashSet<String>>,
    /// Wrong guesses wait in line, which makes trying many passwords pointless.
    guesses: tokio::sync::Mutex<()>,
}

impl Login {
    pub fn new(password: String) -> Self {
        Self { password, tokens: Mutex::default(), guesses: Default::default() }
    }

    pub fn is_known(&self, headers: &HeaderMap) -> bool {
        let tokens = self.tokens.lock().unwrap();
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(name, value)| name == COOKIE && tokens.contains(value))
    }

    /// Takes the same time wherever the first difference is.
    fn is_right(&self, guess: &str) -> bool {
        let (a, b) = (self.password.as_bytes(), guess.as_bytes());
        let mut different = a.len() ^ b.len();
        for (i, x) in a.iter().enumerate() {
            different |= (x ^ b.get(i).copied().unwrap_or(0)) as usize;
        }
        different == 0
    }
}

#[derive(Deserialize)]
pub struct Guess {
    password: String,
}

pub async fn log_in(State(app): State<Shared>, Json(guess): Json<Guess>) -> Response {
    let Some(login) = &app.login else { return StatusCode::NOT_FOUND.into_response() };
    let _turn = login.guesses.lock().await;
    if !login.is_right(&guess.password) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return (StatusCode::UNAUTHORIZED, "That password is not right.").into_response();
    }
    let token = crate::new_token();
    let mut tokens = login.tokens.lock().unwrap();
    if tokens.len() >= MOST_LOGINS {
        tokens.clear();
    }
    tokens.insert(token.clone());
    let cookie = format!("{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict");
    ([(header::SET_COOKIE, cookie)], "ok").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_and_cookies() {
        let login = Login::new("correct horse".into());
        assert!(login.is_right("correct horse"));
        for wrong in ["", "correct", "correct horsf", "correct horse "] {
            assert!(!login.is_right(wrong));
        }
        login.tokens.lock().unwrap().insert("abc".into());
        let known = |cookie: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, cookie.parse().unwrap());
            login.is_known(&h)
        };
        assert!(known("other=1; fusionstitch=abc"));
        assert!(
            !known("fusionstitch=abcd") && !known("x=abc") && !login.is_known(&HeaderMap::new())
        );
    }
}
