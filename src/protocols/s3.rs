use std::collections::HashMap;
use std::sync::OnceLock;

use http::{Request, Response, Uri};
use log::debug;
use opendal::raw::{HttpBody, HttpClient, HttpFetch};
use opendal::{services, Buffer, Operator};

use super::traits::{Capabilities, Protocol};
use crate::core::error::{Error, Result};

static S3_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn shared_s3_reqwest_client() -> reqwest::Client {
    S3_HTTP_CLIENT.get_or_init(reqwest::Client::new).clone()
}

/// 修复 OpenDAL 0.53 `percent_encode_path` 未编码 `! ' ( ) *` 导致与 AWS SigV4 (`reqsign`)
/// CanonicalURI 不一致，在 Ceph RGW / Nginx 等严格 S3 网关上触发 HTTP 403 的问题。
///
/// 在 `reqsign` 完成签名之后、请求发出之前，将 URI 的 path 与 query 中未编码的
/// `! ' ( ) *` 按 RFC 3986 编码为 `%21 %27 %28 %29 %2A`，与 AWS SDK 线上行为完全对齐。
#[derive(Clone)]
struct Rfc3986S3HttpClient {
    inner: reqwest::Client,
}

impl Rfc3986S3HttpClient {
    fn new() -> Self {
        Self {
            inner: shared_s3_reqwest_client(),
        }
    }
}

fn encode_aws_uri_special_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '!' => out.push_str("%21"),
            '\'' => out.push_str("%27"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '*' => out.push_str("%2A"),
            other => out.push(other),
        }
    }
    out
}

fn rewrite_uri_for_aws_rfc3986(uri: &Uri) -> Uri {
    let Some(pq) = uri.path_and_query() else {
        return uri.clone();
    };
    let raw = pq.as_str();
    if !raw.contains(['!', '\'', '(', ')', '*']) {
        return uri.clone();
    }

    let encoded_pq = encode_aws_uri_special_chars(raw);
    let mut parts = uri.clone().into_parts();
    match encoded_pq.parse() {
        Ok(new_pq) => {
            parts.path_and_query = Some(new_pq);
            Uri::from_parts(parts).unwrap_or_else(|_| uri.clone())
        }
        Err(_) => uri.clone(),
    }
}

impl HttpFetch for Rfc3986S3HttpClient {
    async fn fetch(&self, mut req: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let rewritten = rewrite_uri_for_aws_rfc3986(req.uri());
        *req.uri_mut() = rewritten;
        self.inner.fetch(req).await
    }
}

#[derive(Debug)]
pub struct S3Protocol {
    bucket: String,
    region: String,
    endpoint: Option<String>,
    access_key: String,
    secret_key: String,
    path_style: bool,
    virtual_host_style: bool,
}

impl S3Protocol {
    pub fn new(
        bucket: String,
        region: String,
        access_key: String,
        secret_key: String,
        endpoint: Option<String>,
        path_style: bool,
    ) -> Self {
        Self {
            bucket,
            region,
            endpoint,
            access_key,
            secret_key,
            path_style,
            virtual_host_style: false,
        }
    }

    pub fn from_config(config: &HashMap<String, String>) -> Result<Self> {
        let bucket = config
            .get("bucket")
            .ok_or_else(|| Error::new_config("S3配置缺少 'bucket' 参数"))?
            .clone();

        let region = config
            .get("region")
            .ok_or_else(|| Error::new_config("S3配置缺少 'region' 参数"))?
            .clone();

        let access_key = config
            .get("access_key")
            .ok_or_else(|| Error::new_config("S3配置缺少 'access_key' 参数"))?
            .clone();

        let secret_key = config
            .get("secret_key")
            .ok_or_else(|| Error::new_config("S3配置缺少 'secret_key' 参数"))?
            .clone();

        let endpoint = config
            .get("endpoint")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());

        let path_style = config
            .get("path_style")
            .map(|v| v.to_lowercase() == "true")
            .unwrap_or(false);

        let virtual_host_style = config
            .get("enable_virtual_host_style")
            .map(|v| v.to_lowercase() == "true")
            .unwrap_or(false);

        let mut protocol = Self::new(bucket, region, access_key, secret_key, endpoint, path_style);
        protocol.virtual_host_style = virtual_host_style;
        Ok(protocol)
    }
}

impl Protocol for S3Protocol {
    fn create_operator(&self) -> Result<Operator> {
        debug!(
            "创建 S3 操作符, bucket: {}, region: {}",
            self.bucket, self.region
        );

        let mut builder = services::S3::default()
            .bucket(&self.bucket)
            .region(&self.region)
            .access_key_id(&self.access_key)
            .secret_access_key(&self.secret_key)
            .disable_config_load()
            .disable_ec2_metadata();

        if let Some(endpoint) = &self.endpoint {
            debug!("使用自定义端点: {}", endpoint);
            builder = builder.endpoint(endpoint);
        }

        if self.virtual_host_style && !self.path_style {
            debug!("启用 Virtual-Host Style 访问");
            builder = builder.enable_virtual_host_style();
        }

        let op = match Operator::new(builder) {
            Ok(op_builder) => op_builder.finish(),
            Err(e) => return Err(Error::from(e)),
        };
        op.update_http_client(|_| HttpClient::with(Rfc3986S3HttpClient::new()));

        Ok(op)
    }

    fn get_id(&self) -> String {
        format!("s3:{}", self.bucket)
    }

    fn get_name(&self) -> String {
        if let Some(endpoint) = &self.endpoint {
            format!("S3 ({}) @ {}", self.bucket, endpoint)
        } else {
            format!("S3 ({}) @ {}", self.bucket, self.region)
        }
    }

    fn get_capabilities(&self) -> Capabilities {
        Capabilities::default()
            .with_list(true)
            .with_read(true)
            .with_write(true)
            .with_delete(true)
            .with_create_dir(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_rfc3986_special_chars_in_s3_uri_path_and_query() {
        let raw_uri: Uri = "http://s3.internal:8080/csvs/excel/2026-11-03/009795283288-%E5%B9%BF*%E7%BB%8FExcel(%E6%97%A0%E7%9B%96%E7%AB%A0%E7%89%88)-20261102.xlsx"
            .parse()
            .unwrap();
        let rewritten = rewrite_uri_for_aws_rfc3986(&raw_uri);
        assert_eq!(
            rewritten.to_string(),
            "http://s3.internal:8080/csvs/excel/2026-11-03/009795283288-%E5%B9%BF%2A%E7%BB%8FExcel%28%E6%97%A0%E7%9B%96%E7%AB%A0%E7%89%88%29-20261102.xlsx"
        );

        // 确认 reqwest::Url 不会把 %2A / %28 / %29 反向解码
        let parsed = reqwest::Url::parse(&rewritten.to_string()).unwrap();
        assert_eq!(parsed.as_str(), rewritten.to_string());
    }

    #[test]
    fn rewrites_list_prefix_query_while_preserving_delimiters() {
        let raw_uri: Uri =
            "http://s3.internal:8080/csvs?list-type=2&prefix=dir(1)/*a'b!c/&delimiter=/"
                .parse()
                .unwrap();
        let rewritten = rewrite_uri_for_aws_rfc3986(&raw_uri);
        assert_eq!(
            rewritten.to_string(),
            "http://s3.internal:8080/csvs?list-type=2&prefix=dir%281%29/%2Aa%27b%21c/&delimiter=/"
        );
    }

    #[test]
    fn leaves_normal_s3_uri_unchanged() {
        let raw_uri: Uri = "https://s3.us-east-1.amazonaws.com/bucket/a/b-c_d.e~f.csv"
            .parse()
            .unwrap();
        let rewritten = rewrite_uri_for_aws_rfc3986(&raw_uri);
        assert_eq!(rewritten, raw_uri);
    }
}
