use super::*;
use tempfile::NamedTempFile;

fn source(values: &[&str]) -> Source {
    Source {
        linked: false,
        kind: SourceKind::Values(values.iter().map(|s| s.as_bytes().to_vec()).collect()),
    }
}
fn collect(opts: InputOptions) -> Vec<Job> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let producer = std::thread::spawn(move || produce(opts, tx));
    let mut list = Vec::new();
    while let Some(job) = rx.blocking_recv() {
        assert_eq!(job.seq, list.len() + 1);
        list.push(job);
    }
    producer.join().unwrap().unwrap();
    list
}
fn lines(opts: InputOptions) -> Vec<String> {
    collect(opts)
        .into_iter()
        .map(|job| String::from_utf8(job.args.join(&b'|')).unwrap())
        .collect()
}

#[test]
fn product_zips_only_adjacent_linked_sources() {
    let mut last = source(&["1", "2"]);
    last.linked = true;
    let opts = InputOptions {
        sources: vec![
            source(&["A", "B"]),
            source(&["x", "y", "z"]),
            last,
            source(&["p", "q"]),
        ],
        ..Default::default()
    };
    assert_eq!(
        lines(opts),
        [
            "A|x|1|p", "A|x|1|q", "A|y|2|p", "A|y|2|q", "B|x|1|p", "B|x|1|q", "B|y|2|p", "B|y|2|q"
        ]
    );
}

#[test]
fn link_recycles_shorter_inputs() {
    let opts = InputOptions {
        sources: vec![
            source(&["A", "B"]),
            source(&["x", "y", "z"]),
            source(&["1", "2", "3", "4", "5"]),
        ],
        link: true,
        ..Default::default()
    };
    assert_eq!(lines(opts), ["A|x|1", "B|y|2", "A|z|3", "B|x|4", "A|y|5"]);
}

#[test]
fn cartesian_empty_source_replaced_with_empty_argument() {
    assert!(
        lines(InputOptions {
            sources: vec![source(&[])],
            ..Default::default()
        })
        .is_empty()
    );
    assert_eq!(
        lines(InputOptions {
            sources: vec![source(&["A", "B"]), source(&[])],
            ..Default::default()
        }),
        ["A|", "B|"]
    );
}

#[test]
fn literal_nul_non_utf8_and_partial_input() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"skip\0a\nb\0\xff\0last").unwrap();
    let opts = InputOptions {
        sources: vec![Source {
            linked: false,
            kind: SourceKind::File(file.path().to_owned()),
        }],
        delimiter: Some(vec![0]),
        skip_first_line: true,
        max_args: Some(2),
        ..Default::default()
    };
    let rows = collect(opts);
    assert_eq!(rows[0].args, [b"a\nb".to_vec(), vec![255]]);
    assert_eq!(rows[1].args, [b"last".to_vec()]);
}

#[test]
fn multibyte_delimiter_eof_and_whitespace() {
    let opts = InputOptions {
        sources: vec![source(&[" left <> <>right<>STOP<>never"])],
        delimiter: Some(b"<>".to_vec()),
        trim: Some("l".into()),
        skip_empty: true,
        eof: Some(b"STOP".to_vec()),
        ..Default::default()
    };
    assert_eq!(lines(opts), ["left ", "right"]);
}

#[test]
fn tab_headers_multiple_tables() {
    let opts = InputOptions {
        sources: vec![
            source(&["first\tlast", "Sam\tWu"]),
            source(&["city", "Tokyo"]),
        ],
        header: Some(":".into()),
        ..Default::default()
    };
    let list = collect(opts);
    let job = &list[0];
    assert_eq!(job.headers["first"], 1);
    assert_eq!(job.headers["last"], 2);
    assert_eq!(job.headers["city"], 3);
    assert_eq!(job.args.join(&b'|'), b"Sam|Wu|Tokyo");
}

#[test]
fn regex_columns_trim_and_keep_empty() {
    let opts = InputOptions {
        sources: vec![source(&[" a  , b ; ", " , , c"])],
        colsep: Some("[,;]".into()),
        ..Default::default()
    };
    assert_eq!(lines(opts), ["a|b|", "||c"]);
}

#[test]
fn captures_preserve_missing_groups_and_non_utf8_columns() {
    let fields = |pattern: &str, input: &[u8]| {
        Columns::new(&InputOptions {
            colsep: Some(pattern.into()),
            ..Default::default()
        })
        .unwrap()
        .fields(input.to_vec())
        .unwrap()
        .join(&b'|')
    };
    assert_eq!(fields("(,)|(;)", b"a,b;c"), b"a|,||b||;|c");
    assert_eq!(fields("(?=,)", b",a,b"), b",a|,b");
    assert_eq!(fields("(?<=a)(,)", b"\xffa,b\xfe"), b"\xffa|,|b\xfe");
    assert_eq!(fields(r"([,;])\1", b"a;;b"), b"a|;|b");
    assert_eq!(fields(r"(?=b)", b""), b"");
    assert_eq!(fields("()", b"ab"), b"a||b||");
    assert_eq!(
        fields(r"\d+", "Ａ２Ｂ3Ｃ".as_bytes()),
        "Ａ２Ｂ|Ｃ".as_bytes()
    );
    assert_eq!(fields(r"\W", b"A\xffB"), b"A|B");
}

#[test]
fn csv_rejects_malformed_quotes_without_accepting_a_partial_record() {
    for malformed in [
        "a,\"never closed",
        "a,un\"quoted",
        "\"a\" text,b",
        "x\rz,y",
        "a,\"b\"\"c",
        "\"one\nnext\"after,two",
    ] {
        let opts = InputOptions {
            csv: true,
            ..Default::default()
        };
        let cols = Columns::new(&opts).unwrap();
        let input = BufReader::new(Box::new(Cursor::new(malformed.as_bytes())) as Box<dyn Read>);
        let mut table = Table::new(input, &opts, &cols);
        let err = table.record(&opts, &cols).unwrap_err();
        assert!(err.to_string().contains("CSV"), "{malformed:?}: {err}");
    }
}

#[test]
fn csv_crlf_preserves_quoted_newlines_and_escaped_quotes() {
    let rows = lines(InputOptions {
        sources: vec![source(&[
            "x;\"a\r\n\"\"b\"\"\r\nc\"\r",
            "\r",
            "\"\"\"\";end\r",
        ])],
        csv: true,
        colsep: Some(";".into()),
        ..Default::default()
    });
    assert_eq!(rows, ["x|a\r\n\"b\"\r\nc", "", "\"|end"]);
}

#[test]
fn csv_preserves_blank_rows_and_filters_raw_bytes() {
    let input = InputOptions {
        sources: vec![source(&[
            "", "\"\"", " ", "\" \"", ",", "\"END\"", "", "END", "tail",
        ])],
        csv: true,
        eof: Some(b"END".to_vec()),
        ..Default::default()
    };
    assert_eq!(lines(input.clone()), ["", "", " ", " ", "|", "END", ""]);
    assert_eq!(
        lines(InputOptions {
            skip_empty: true,
            ..input
        }),
        ["", " ", "|", "END"]
    );
}

#[test]
fn csv_buffer_boundaries_do_not_turn_embedded_blank_lines_into_records() {
    let value = format!("{}\"\"\n\nsecond", "a".repeat(32768));
    let quoted = format!("\"{value}\",b");
    let input = InputOptions {
        sources: vec![source(&["", &quoted, "", "last,row"])],
        csv: true,
        // Decode the entire field without passing 32 KiB to the OS command line.
        sizing_template: Some(Box::new(crate::model::TemplateOptions {
            command: vec!["echo".into(), "{#}".into()],
            ..Default::default()
        })),
        ..Default::default()
    };
    let rows = lines(input);
    assert_eq!(rows[0], "");
    assert_eq!(rows[1], format!("{}|b", value.replace("\"\"", "\"")));
    assert_eq!(rows[2..], ["", "last|row"]);
}

#[test]
fn csv_quoted_multiline() {
    let opts = InputOptions {
        sources: vec![source(&[
            "name,foo",
            "\"a,b\",\"one\ntwo\"",
            "c,\"three\"\"four\"",
        ])],
        csv: true,
        header: Some(":".into()),
        ..Default::default()
    };
    assert_eq!(lines(opts), ["a,b|one\ntwo", "c|three\"four"]);
}

#[test]
fn xargs_balance_and_line_continuations() {
    let opts = InputOptions {
        sources: vec![source(&["1", "2", "3", "4", "5", "6"])],
        xargs: true,
        jobs: 2,
        max_args: Some(3),
        ..Default::default()
    };
    assert_eq!(lines(opts), ["1|2|3", "4|5", "6"]);
    let opts = InputOptions {
        sources: vec![source(&["1", "2", "3", "4", "5", "6", "7"])],
        xargs: true,
        jobs: 2,
        ..Default::default()
    };
    assert_eq!(lines(opts), ["1|2|3|4", "5|6|7"]);
    let opts = InputOptions {
        sources: vec![source(&["A", "B ", "C ", "D", "E", "F", "G"])],
        max_lines: Some(2),
        ..Default::default()
    };
    assert_eq!(lines(opts), ["A|B C D", "E|F", "G"]);
}

#[test]
fn pipepart_seeks_to_boundary_after_block() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"X1\nX2\nX3\nX4\nX5\nX6\nX7").unwrap();
    let opts = InputOptions {
        sources: vec![Source {
            linked: false,
            kind: SourceKind::File(file.path().to_owned()),
        }],
        pipepart: true,
        block: 6,
        recend: b"\n".to_vec(),
        ..Default::default()
    };
    let jobs = collect(opts);
    let ranges: Vec<_> = jobs
        .into_iter()
        .map(|j| match j.payload.unwrap() {
            Payload::File { offset, len, .. } => (offset, len),
            _ => panic!("expected file ranges"),
        })
        .collect();
    assert_eq!(ranges, [(0, 9), (9, 9), (18, 2)]);
}

#[test]
fn closing_channel_stops_product() {
    let opts = InputOptions {
        sources: (0..60).map(|_| source(&["a", "b"])).collect(),
        ..Default::default()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    produce(opts, tx).unwrap();
}

#[test]
fn count_jobs_replays_large_batches_and_reuses_headers() {
    let (source, incoming) = tokio::sync::mpsc::channel(32);
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let (total, count) = tokio::sync::oneshot::channel();
    let headers = Arc::new(HashMap::from([("column".to_string(), 1)]));
    for seq in 1..=20 {
        source
            .blocking_send(Job {
                seq,
                headers: headers.clone(),
                args: vec![vec![seq as u8; 64 * 1024]],
                payload: None,
            })
            .unwrap();
    }
    drop(source);
    count_jobs(incoming, tx, total, None).unwrap();
    assert_eq!(count.blocking_recv().unwrap(), 20);
    for seq in 1..=20 {
        let job = rx.blocking_recv().unwrap();
        assert_eq!(job.seq, seq);
        assert_eq!(job.args[0], vec![seq as u8; 64 * 1024]);
        assert!(Arc::ptr_eq(&headers, &job.headers));
    }
    assert!(rx.blocking_recv().is_none());
}

#[test]
fn counting_rejects_pipe_payloads_and_stops_on_closed_output() {
    let (source, incoming) = tokio::sync::mpsc::channel(1);
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let (total, _count) = tokio::sync::oneshot::channel();
    source
        .blocking_send(Job {
            seq: 1,
            headers: Arc::default(),
            args: vec![],
            payload: Some(Payload::Bytes(bytes::Bytes::from_static(b"x"))),
        })
        .unwrap();
    assert!(count_jobs(incoming, tx, total, None).is_err());
    let (_source, incoming) = tokio::sync::mpsc::channel(1);
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    let (total, count) = tokio::sync::oneshot::channel();
    count_jobs(incoming, tx, total, None).unwrap();
    assert!(count.blocking_recv().is_err());
}

#[test]
fn shuffle_preserves_multiset() {
    let mut result = lines(InputOptions {
        sources: vec![source(&["A", "B", "B"]), source(&["1", "2"])],
        shuf: true,
        ..Default::default()
    });
    result.sort();
    assert_eq!(result, ["A|1", "A|2", "B|1", "B|1", "B|2", "B|2"]);
}

#[test]
fn pipepart_groups_consecutive_rows_by_column_number() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"key,v\na,1\na,2\nb,3\na,4\n").unwrap();
    let opts = InputOptions {
        sources: vec![Source {
            linked: false,
            kind: SourceKind::File(file.path().to_owned()),
        }],
        pipepart: true,
        group_by: Some("1".into()),
        max_args: Some(1),
        colsep: Some(",".into()),
        header: Some(":".into()),
        ..Default::default()
    };
    let chunks: Vec<_> = collect(opts)
        .into_iter()
        .map(|job| match job.payload.unwrap() {
            Payload::Bytes(bytes) => bytes.to_vec(),
            _ => panic!("small groups should stay in memory"),
        })
        .collect();
    assert_eq!(
        chunks,
        [
            b"key,v\na,1\na,2\n".as_slice(),
            b"key,v\nb,3\n",
            b"key,v\na,4\n"
        ]
    );
}
