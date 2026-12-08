#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-system-configuration-editor — config file CLI.

use std::path::Path;
use std::process::ExitCode;
use system_configuration_editor as lib;

fn usage() -> ! {
    eprintln!("usage: sigmaos-system-configuration-editor <cmd> <file> [args]");
    eprintln!("  get <file> <section> <key>   print a value");
    eprintln!("  set <file> <section> <key> <value> [--backup]");
    eprintln!("  del <file> <section> <key> [--backup]");
    eprintln!("  list <file> [section]       list keys (or one section)");
    eprintln!("  sections <file>             list sections");
    eprintln!("  validate <file>             check for duplicates/errors");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        usage();
    }
    let cmd = args[0].as_str();
    let file = Path::new(&args[1]);
    let backup = args.iter().any(|a| a == "--backup");

    match cmd {
        "get" if args.len() == 4 => match lib::Document::load(file) {
            Ok(d) => match d.get(&args[2], &args[3]) {
                Some(v) => {
                    println!("{v}");
                    ExitCode::SUCCESS
                }
                None => ExitCode::FAILURE,
            },
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        "set" if args.len() >= 5 => match lib::Document::load(file) {
            Ok(mut d) => match d.set(&args[2], &args[3], &args[4]) {
                Ok(()) => match d.save(backup) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("save error: {e}");
                        ExitCode::FAILURE
                    }
                },
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        "del" if args.len() >= 4 => match lib::Document::load(file) {
            Ok(mut d) => {
                if d.delete(&args[2], &args[3]) {
                    match d.save(backup) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => {
                            eprintln!("save error: {e}");
                            ExitCode::FAILURE
                        }
                    }
                } else {
                    eprintln!("key not found");
                    ExitCode::FAILURE
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        "list" => match lib::Document::load(file) {
            Ok(d) => {
                if args.len() == 3 {
                    for (k, v) in d.section(&args[2]) {
                        println!("{k} = {v}");
                    }
                } else {
                    for s in d.sections() {
                        println!("[{s}]");
                        for (k, v) in d.section(s) {
                            println!("  {k} = {v}");
                        }
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        "sections" => match lib::Document::load(file) {
            Ok(d) => {
                for s in d.sections() {
                    println!("{s}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        "validate" => match lib::Document::load(file) {
            Ok(d) => match d.validate() {
                Ok(()) => {
                    println!("ok");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("invalid: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        _ => usage(),
    }
}
