class RexTypst < Formula
  desc "Live Typst preview in a Rex pane, drawn with kitty graphics"
  homepage "https://github.com/CiaranMcDonnell/rex-typst"
  url "https://github.com/CiaranMcDonnell/rex-typst.git", tag: "v0.1.0"
  head "https://github.com/CiaranMcDonnell/rex-typst.git", branch: "main"

  depends_on "rust" => :build

  on_linux do
    depends_on "pkgconf" => :build
    depends_on "openssl@3"
  end

  def install
    system "cargo", "install", *std_cargo_args

    # Rex may not have Homebrew on its PATH, or may find an older copy first.
    # The "opt" path stays the same across upgrades.
    inreplace "rex/rex-typst.lua", '  bin = "rex-typst",', "  bin = \"#{opt_bin}/rex-typst\","
    pkgshare.install "rex/rex-typst.lua", "rex/setup.sh"
    (bin/"rex-typst-setup").write <<~SH
      #!/bin/sh
      exec sh "#{opt_pkgshare}/setup.sh" "$@"
    SH
  end

  def caveats
    <<~EOS
      To add rex-typst to your Rex config, run:
        rex-typst-setup

      After an upgrade, run: rex config reload
      Before uninstalling, run: rex-typst-setup --uninstall
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/rex-typst --version") unless head?

    ENV["XDG_CONFIG_HOME"] = testpath
    system bin/"rex-typst-setup"
    assert_match "#{opt_bin}/rex-typst", (testpath/"rex/rex-typst.lua").read
    assert_match 'require("rex-typst").setup{}', (testpath/"rex/init.lua").read
  end
end
