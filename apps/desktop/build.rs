//! Gives `rlex.exe` its icon, and the name Windows shows for it in Task Manager and when
//! it asks whether to let Rlex through the firewall.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(windows)]
    {
        println!("cargo::rerun-if-changed=../../assets/windows/rlex.ico");
        winresource::WindowsResource::new()
            .set_icon("../../assets/windows/rlex.ico")
            .set("ProductName", "Rlex")
            .set("FileDescription", "Rlex")
            .compile()
            .expect("the exe's icon and name");
    }
}
