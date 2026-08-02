fn main() {
    #[cfg(feature = "gui")]
    {
        slint_build::compile("ui/app.slint").expect("failed to compile Slint UI");
    }
    // Garante uma nova compilação se a UI mudar.
    println!("cargo:rerun-if-changed=ui/app.slint");
}
