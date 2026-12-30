//! The prepared request as code: curl, raw HTTP, JavaScript fetch, Python requests,
//! PowerShell, Go, wget.

use crate::http::Prepared;

pub const LANGS: [&str; 8] = ["cURL (bash)", "cURL (Windows cmd)", "HTTP", "JavaScript fetch", "Python requests", "PowerShell", "Go net/http", "wget"];

fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn cmd(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\"").replace('%', "%%"))
}

fn js(s: &str) -> String {
    sc_base::json::Value::String(s.to_string()).to_string()
}

fn ps(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn body_text(p: &Prepared) -> Option<String> {
    if p.body.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&p.body).into_owned())
    }
}

pub fn generate(lang: usize, p: &Prepared) -> String {
    let body = body_text(p);
    match lang {
        0 | 1 => {
            let (q, nl): (fn(&str) -> String, &str) = if lang == 0 { (sh, " \\\n  ") } else { (cmd, " ^\n  ") };
            let mut s = format!("curl -X {} {}", p.method, q(&p.url));
            for (k, v) in &p.headers {
                s.push_str(&format!("{nl}-H {}", q(&format!("{k}: {v}"))));
            }
            if let Some(b) = &body {
                s.push_str(&format!("{nl}--data-raw {}", q(b)));
            }
            s
        }
        2 => p.raw(),
        3 => {
            let mut s = format!("const response = await fetch({}, {{\n  method: {},\n  headers: {{\n", js(&p.url), js(&p.method));
            for (k, v) in &p.headers {
                s.push_str(&format!("    {}: {},\n", js(k), js(v)));
            }
            s.push_str("  },\n");
            if let Some(b) = &body {
                s.push_str(&format!("  body: {},\n", js(b)));
            }
            s.push_str("});\nconsole.log(response.status, await response.text());");
            s
        }
        4 => {
            let mut s = "import requests\n\nheaders = {\n".to_string();
            for (k, v) in &p.headers {
                s.push_str(&format!("    {}: {},\n", js(k), js(v)));
            }
            s.push_str("}\n");
            let data = match &body {
                Some(b) => {
                    s.push_str(&format!("data = {}\n", js(b)));
                    ", data=data.encode(\"utf-8\")"
                }
                None => "",
            };
            s.push_str(&format!("\nresponse = requests.request({}, {}, headers=headers{data})\nprint(response.status_code)\nprint(response.text)", js(&p.method), js(&p.url)));
            s
        }
        5 => {
            let mut s = "$headers = @{\n".to_string();
            for (k, v) in &p.headers {
                if !k.eq_ignore_ascii_case("content-type") {
                    s.push_str(&format!("    {} = {}\n", ps(k), ps(v)));
                }
            }
            s.push_str("}\n");
            let mut call = format!("$response = Invoke-WebRequest -Uri {} -Method {} -Headers $headers", ps(&p.url), ps(&p.method));
            if let Some(t) = p.header("content-type") {
                call.push_str(&format!(" -ContentType {}", ps(t)));
            }
            if let Some(b) = &body {
                s.push_str(&format!("$body = {}\n", ps(b)));
                call.push_str(" -Body $body");
            }
            s.push_str(&call);
            s.push_str(" -SkipHttpErrorCheck\n$response.StatusCode\n$response.Content");
            s
        }
        6 => {
            let mut s = "package main\n\nimport (\n\t\"fmt\"\n\t\"io\"\n\t\"net/http\"\n\t\"strings\"\n)\n\nfunc main() {\n".to_string();
            s.push_str(&format!("\tbody := strings.NewReader({})\n", js(body.as_deref().unwrap_or(""))));
            s.push_str(&format!("\treq, err := http.NewRequest({}, {}, body)\n\tif err != nil {{\n\t\tpanic(err)\n\t}}\n", js(&p.method), js(&p.url)));
            for (k, v) in &p.headers {
                s.push_str(&format!("\treq.Header.Add({}, {})\n", js(k), js(v)));
            }
            s.push_str("\tres, err := http.DefaultClient.Do(req)\n\tif err != nil {\n\t\tpanic(err)\n\t}\n\tdefer res.Body.Close()\n\tb, _ := io.ReadAll(res.Body)\n\tfmt.Println(res.StatusCode, string(b))\n}");
            s
        }
        _ => {
            let mut s = format!("wget --method={} --output-document=- --content-on-error", p.method);
            for (k, v) in &p.headers {
                s.push_str(&format!(" \\\n  --header={}", sh(&format!("{k}: {v}"))));
            }
            if let Some(b) = &body {
                s.push_str(&format!(" \\\n  --body-data={}", sh(b)));
            }
            s.push_str(&format!(" \\\n  {}", sh(&p.url)));
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        let p = Prepared { method: "POST".into(), url: "https://x.io/a?b=1".into(), headers: vec![("Content-Type".into(), "application/json".into())], body: br#"{"it's":"50%"}"#.to_vec(), form_body: false };
        let c = generate(0, &p);
        assert!(c.contains(r#"--data-raw '{"it'\''s":"50%"}'"#), "{c}");
        let w = generate(1, &p);
        assert!(w.contains(r#"--data-raw "{""it's"":""50%%""}""#), "{w}");
        assert!(generate(3, &p).contains(r#"body: "{\"it's\":\"50%\"}""#));
        assert!(generate(5, &p).contains("-ContentType 'application/json'"));
        for l in 0..LANGS.len() {
            assert!(!generate(l, &p).is_empty());
        }
    }
}
