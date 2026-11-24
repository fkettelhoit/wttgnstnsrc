mod compact;
mod downloader;
mod pdf;
mod scraper;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq)]
enum PageResult { Ok, Failed, NoImage }

use clap::Parser;
use futures::stream::{self, StreamExt};

#[derive(Parser)]
#[command(about = "Download Wittgenstein Nachlass facsimiles from wittgensteinsource.org")]
struct Args {
    /// Maximum image width in pixels
    #[arg(long, default_value_t = 2000)]
    max_width: u32,

    /// Base output directory [default: facsimiles/{max_width}px]
    #[arg(long)]
    destination: Option<PathBuf>,

    /// Download all facsimiles, not just CC-licensed ones from the Wren Library
    #[arg(long)]
    all: bool,

    /// Skip these documents (comma-separated names, e.g. Ms-107,Ms-108)
    #[arg(long, value_delimiter = ',', conflicts_with = "only")]
    skip: Vec<String>,

    /// Only download these documents (comma-separated names, e.g. Ms-107,Ms-108)
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,

    /// Number of images to download in parallel
    #[arg(long, default_value_t = 1)]
    parallel: usize,

    /// Generate a PDF for each document. Use --pdf for JPEG q90 (default),
    /// --pdf=75 for custom quality, or --pdf=uncompressed for raw RGB.
    #[arg(long, default_missing_value = "90", num_args = 0..=1)]
    pdf: Option<String>,

    /// Disable parallel WebP conversion
    #[arg(long)]
    webp_slow: bool,

    /// Download only this page, e.g. --page Ts-238,88middle87middle (repeatable).
    /// Bypasses the document listings on wittgensteinsource.org (pages the bulk run
    /// missed). With --pdf, writes pdf/<doc>.pages.pdf with just these pages, to be
    /// merged into the existing pdf/<doc>.pdf with splice_pdf.py.
    #[arg(long = "page", value_name = "DOC,PAGE")]
    pages: Vec<String>,
}

/// Download one page as PNG, retrying with increasing fallback widths.
async fn download_page(doc: &str, page: &str, png_dir: &Path, max_width: u32, target_width: u32) -> PageResult {
    let dzi_url = scraper::build_dzi_url(doc, page);
    let output_path = png_dir.join(doc).join(format!("{page}.png"));
    if output_path.exists() {
        return PageResult::Ok;
    }
    for retry in 1..=3 {
        let fallback_width = max_width * (1 << retry);
        match downloader::download_dzi_with_fallback(&dzi_url, &output_path, max_width, target_width, fallback_width).await {
            Ok(_) => return PageResult::Ok,
            Err(e) => {
                let msg = shorten_error(&e);
                if msg == "couldn't find a zoomable image" {
                    eprintln!("  No zoomable image for {doc}/{page}");
                    return PageResult::NoImage;
                }
                eprintln!("  Retry {retry}/3 failed for {doc}/{page}: {msg}");
            }
        }
    }
    eprintln!("Failed {doc}/{page} after 3 retries");
    PageResult::Failed
}

/// `--page` mode: download the given pages and convert them to WebP.
async fn download_single_pages(args: &Args, png_dir: &Path, webp_dir: &Path, pdf_dir: &Path) -> anyhow::Result<()> {
    let mut by_doc: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for spec in &args.pages {
        let Some((doc, page)) = spec.split_once(',') else {
            anyhow::bail!("--page expects DOC,PAGE (e.g. Ts-238,88middle87middle), got {spec}");
        };
        let entry = (doc.to_string(), page.to_string());
        match by_doc.iter_mut().find(|(d, _)| d == doc) {
            Some((_, pages)) => pages.push(entry),
            None => by_doc.push((doc.to_string(), vec![entry])),
        }
    }
    let mut problems = Vec::new();
    for (doc, pages) in &by_doc {
        let target_width = detect_target_width(&png_dir.join(doc), args.max_width);
        for (_, page) in pages {
            println!("{doc}/{page}");
            match download_page(doc, page, png_dir, args.max_width, target_width).await {
                PageResult::Ok => {}
                PageResult::NoImage => problems.push(format!("{doc}/{page}: no zoomable image")),
                PageResult::Failed => problems.push(format!("{doc}/{page}: download failed")),
            }
        }
        compact::convert_to_webp(pages, &png_dir.join(doc), &webp_dir.join(doc), 80.0, args.webp_slow)?;
        if let Some(ref quality_str) = args.pdf {
            let jpeg_quality = (quality_str != "uncompressed").then(|| quality_str.parse::<u8>().unwrap_or(90));
            std::fs::create_dir_all(pdf_dir)?;
            let pdf_path = pdf_dir.join(format!("{doc}.pages.pdf"));
            pdf::generate_pdf(doc, pages, &png_dir.join(doc), &pdf_path, jpeg_quality)?;
            println!("Created {} (merge with splice_pdf.py)", pdf_path.display());
        }
    }
    if problems.is_empty() {
        println!("Done. All {} pages downloaded.", args.pages.len());
    } else {
        eprintln!("Done, with problems:");
        for p in &problems {
            eprintln!("  {p}");
        }
    }
    Ok(())
}

/// Look at existing PNGs in doc_dir and return the most common width.
/// Falls back to max_width if no PNGs exist yet.
fn detect_target_width(doc_dir: &Path, max_width: u32) -> u32 {
    let entries = match std::fs::read_dir(doc_dir) {
        Ok(e) => e,
        Err(_) => return max_width,
    };

    let mut width_counts: HashMap<u32, usize> = HashMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("png")
            && let Ok((w, _)) = image::image_dimensions(&path)
        {
            *width_counts.entry(w).or_insert(0) += 1;
        }
    }

    width_counts
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .map(|(w, _)| w)
        .unwrap_or(max_width)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let max_width = args.max_width;
    let base_dir = args.destination.clone()
        .unwrap_or_else(|| PathBuf::from(format!("facsimiles/{max_width}px")));
    let png_dir = base_dir.join("png");
    let webp_dir = base_dir.join("webp");
    let pdf_dir = base_dir.join("pdf");

    if !args.pages.is_empty() {
        return download_single_pages(&args, &png_dir, &webp_dir, &pdf_dir).await;
    }

    println!("Fetching document names from wittgensteinsource.org...");
    let doc_links = scraper::fetch_document_links(!args.all).await?;
    let total_docs = doc_links.len();
    println!("Found {total_docs} documents.");

    let failed_pages: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let total_no_image = AtomicU32::new(0);
    let empty_docs: Mutex<Vec<String>> = Mutex::new(Vec::new());

    for (doc_idx, doc_url) in doc_links.iter().enumerate() {
        let doc_num = doc_idx + 1;

        let mut doc_ok = false;
        for doc_attempt in 1..=3 {
            let pages = match scraper::fetch_pages_for_doc(doc_url).await {
                Ok(pages) => pages,
                Err(e) => {
                    eprintln!("Error fetching pages for {doc_url} (attempt {doc_attempt}/3): {e}");
                    continue;
                }
            };

            if pages.is_empty() {
                doc_ok = true;
                break;
            }

            let doc_name = &pages[0].0;

            if !args.skip.is_empty() && args.skip.iter().any(|s| s == doc_name) {
                println!("[{doc_num}/{total_docs}] Skipping {doc_name}");
                doc_ok = true;
                break;
            }
            if !args.only.is_empty() && !args.only.iter().any(|s| s == doc_name) {
                println!("[{doc_num}/{total_docs}] Skipping {doc_name} (not in --only list)");
                doc_ok = true;
                break;
            }

            let total_pages = pages.len();
            let doc_dir = png_dir.join(doc_name);
            let target_width = detect_target_width(&doc_dir, max_width);

            let results: Vec<PageResult> = stream::iter(pages.iter().enumerate())
                .map(|(page_idx, (doc, page))| {
                    let output_path = png_dir.join(doc).join(format!("{page}.png"));
                    let failed_pages = &failed_pages;
                    let total_no_image = &total_no_image;
                    let png_dir = &png_dir;
                    async move {
                        if output_path.exists() {
                            return PageResult::Ok;
                        }
                        println!("[{doc_num}/{total_docs}] {doc}/{page} ({}/{})", page_idx + 1, total_pages);
                        let result = download_page(doc, page, png_dir, max_width, target_width).await;
                        match result {
                            PageResult::NoImage => {
                                total_no_image.fetch_add(1, Ordering::Relaxed);
                            }
                            PageResult::Failed => failed_pages.lock().unwrap().push(format!("{doc}/{page}")),
                            PageResult::Ok => {}
                        }
                        result
                    }
                })
                .buffer_unordered(args.parallel)
                .collect()
                .await;

            if results.iter().all(|r| *r == PageResult::NoImage) {
                eprintln!("[{doc_num}/{total_docs}] No zoomable image for any page of {doc_name}, skipping");
                empty_docs.lock().unwrap().push(doc_name.clone());
                doc_ok = true;
                break;
            }

            let has_real_failures = results.contains(&PageResult::Failed);
            if !has_real_failures {
                println!("Completed {doc_name} ({total_pages} pages)");

                // WebP conversion (always runs)
                let webp_doc_dir = webp_dir.join(doc_name);
                println!("Converting to WebP: {doc_name}...");
                match compact::convert_to_webp(&pages, &png_dir.join(doc_name), &webp_doc_dir, 80.0, args.webp_slow) {
                    Ok(_) => {},
                    Err(e) => eprintln!("Warning: WebP conversion failed for {doc_name}: {e}"),
                }

                // PDF generation (if --pdf is set)
                if let Some(ref quality_str) = args.pdf {
                    let jpeg_quality = if quality_str == "uncompressed" {
                        None
                    } else {
                        Some(quality_str.parse::<u8>().unwrap_or(90))
                    };

                    std::fs::create_dir_all(&pdf_dir)?;
                    let pdf_path = pdf_dir.join(format!("{doc_name}.pdf"));
                    if pdf_path.exists() {
                        println!("PDF already exists: {}", pdf_path.display());
                    } else {
                        println!("Generating PDF for {doc_name}...");
                        match pdf::generate_pdf(doc_name, &pages, &png_dir.join(doc_name), &pdf_path, jpeg_quality) {
                            Ok(_) => println!("Created {}", pdf_path.display()),
                            Err(e) => eprintln!("Warning: PDF generation failed for {doc_name}: {e}"),
                        }
                    }
                }

                doc_ok = true;
                break;
            } else {
                eprintln!("Some pages failed, retrying whole document (attempt {doc_attempt}/3)");
            }
        }

        if !doc_ok {
            eprintln!("Giving up on {doc_url} after 3 document-level attempts");
        }
    }

    let mut failed_pages = failed_pages.into_inner().unwrap();
    failed_pages.sort();
    failed_pages.dedup();
    let no_image = total_no_image.load(Ordering::Relaxed);
    match (failed_pages.len(), no_image) {
        (0, 0) => println!("Done. All pages downloaded successfully."),
        (0, n) => println!("Done. {n} pages had no zoomable image."),
        (f, 0) => println!("Done. {f} pages failed to download."),
        (f, n) => println!("Done. {f} pages failed to download. {n} pages had no zoomable image."),
    }
    if !failed_pages.is_empty() {
        for p in &failed_pages {
            eprintln!("  {p}");
        }
    }
    let empty_docs = empty_docs.into_inner().unwrap();
    if !empty_docs.is_empty() {
        eprintln!("Documents without any zoomable image (nothing downloaded):");
        for d in &empty_docs {
            eprintln!("  {d}");
        }
    }
    Ok(())
}

fn shorten_error(e: &anyhow::Error) -> String {
    let text = e.to_string();
    if text.contains("none succeeded") || text.contains("Tried all") {
        return "couldn't find a zoomable image".to_string();
    }
    let first_line = text.lines().next().unwrap_or("unknown error");
    first_line.to_string()
}
