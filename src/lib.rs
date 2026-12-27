//! Mypay: confirms VietQR transfers by reading your own bank accounts.
#![cfg_attr(test, allow(clippy::type_complexity))]

pub mod app;
pub mod bots;
pub mod browser;
pub mod captcha;
pub mod checkout;
pub mod db;
pub mod embed;
pub mod error;
pub mod gates;
pub mod http;
pub mod jobs;
pub mod payment_config;
pub mod payments;
pub mod proxy;
pub mod secrets;
pub mod settings;
pub mod types;
pub mod web;
pub mod webhooks;
