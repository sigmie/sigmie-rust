fn main() {
    #[cfg(feature = "php-gd")]
    {
        let source = "src/semantic/image/gd.c";
        println!("cargo:rerun-if-changed={source}");

        let gd = pkg_config::Config::new()
            .atleast_version("2.3.3")
            .probe("gdlib")
            .expect("php-gd requires libgd 2.3.3 or later and its development files");
        let avif = pkg_config::Config::new()
            .atleast_version("0.9.3")
            .probe("libavif")
            .expect("php-gd requires libavif 0.9.3 or later and its development files");
        cc::Build::new()
            .file(source)
            .includes(gd.include_paths)
            .includes(avif.include_paths)
            .compile("sigmie_gd");
    }
}
