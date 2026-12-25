# Homebrew formula for cmail. This file is the source of truth; the copy users
# install from lives in the tap repository luongnv89/homebrew-tap at
# Formula/cmail.rb, so `brew install luongnv89/tap/cmail` works on macOS and Linux.
# It installs both programs: the cmail CLI and the cmail-app desktop app (#97).
# The class and file name stay Cmail and cmail.rb, so `brew upgrade cmail` from a
# CLI-only release picks up the app too.
#
# Publishing a release (keep `version` in Cargo.toml, VERSION, desktop/Cargo.lock and
# the tag in sync):
#   1. Tag and push the release: git tag vX.Y.Z && git push origin vX.Y.Z
#      (.github/workflows/release.yml then publishes the prebuilt binaries).
#   2. Point `url` and `sha256` at the tag: scripts/update-formula.sh vX.Y.Z
#      The tag must contain desktop/; v0.7.0 does not, so this formula builds
#      only from v0.8.0 on.
#   3. Copy this file to Formula/cmail.rb in luongnv89/homebrew-tap, add cmail to
#      the tap README's formula table, and push it.
#   4. Check it: brew audit --strict --online luongnv89/tap/cmail
#                brew install --build-from-source luongnv89/tap/cmail && brew test cmail
class Cmail < Formula
  desc "Free custom-domain email with Cloudflare Email Routing"
  homepage "https://github.com/luongnv89/cmail"
  url "https://github.com/luongnv89/cmail/archive/refs/tags/v0.8.0.tar.gz"
  sha256 "d4f83465ab5b8963cba4169ff1405b552d484c39fdc8a693d2ef3ac8c2253f08"
  license "MIT"
  head "https://github.com/luongnv89/cmail.git", branch: "main"

  depends_on "rust" => :build # 1.95 or later, for cmail-app

  # cmail-app loads these when it starts; the build links none of them. Where Homebrew
  # brings its own glibc, the distribution's copies are never found (desktop/README.md).
  on_linux do
    depends_on "libx11"
    depends_on "libxcursor"
    depends_on "libxi"
    depends_on "libxkbcommon"
    depends_on "mesa"
    depends_on "wayland"
  end

  def install
    system "cargo", "install", *std_cargo_args
    system "cargo", "install", *std_cargo_args(path: "desktop")
    generate_completions_from_executable(bin/"cmail", "completion")
    return unless OS.mac?

    # `open` and Finder run a bare program in Terminal; a bundle opens as its own app.
    # Its name and identifier differ from the ~/Applications/cmail.app launcher that
    # `cmail app --install-launcher` writes, so macOS keeps the two apart.
    contents = prefix/"cmail-app.app/Contents"
    (contents/"MacOS").mkpath
    cp [bin/"cmail-app", bin/"cmail"], contents/"MacOS" # the app runs the cmail next to it
    icon = buildpath/"src/commands/cmail.icns" # not in the source of v0.8.0
    (contents/"Resources").install icon if icon.exist?
    (contents/"Info.plist").write <<~XML
      <?xml version="1.0" encoding="UTF-8"?>
      <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
      <plist version="1.0">
      <dict>
        <key>CFBundleExecutable</key><string>cmail-app</string>
        <key>CFBundleIdentifier</key><string>io.github.luongnv89.cmail-app</string>
        <key>CFBundleIconFile</key><string>cmail.icns</string>
        <key>CFBundleName</key><string>cmail-app</string>
        <key>CFBundlePackageType</key><string>APPL</string>
      </dict>
      </plist>
    XML
    # The linker signs programs, not bundles; without this, codesign calls the bundle invalid.
    # On Intel the linker signs nothing, and codesign refuses a bundle that holds an
    # unsigned program, so sign cmail first (#110). Signing the bundle also signs cmail-app.
    system "codesign", "--force", "--sign", "-", contents/"MacOS/cmail"
    system "codesign", "--force", "--sign", "-", contents.parent
  end

  def caveats
    <<~EOS
      Configuration lives in ~/.config/cmail/.env (see `cmail config path`).
      Start with:
        cmail config init
        cmail setup
      Open the desktop app with:
        cmail app
      On Linux it needs a graphical session (DISPLAY or WAYLAND_DISPLAY).
      On macOS, put cmail in ~/Applications with:
        cmail app --install-launcher
      GoDaddy automation (--registrar godaddy) additionally needs the gddy CLI.
    EOS
  end

  test do
    assert_match "cmail #{version}", shell_output("#{bin}/cmail --version")
    config = testpath/"cmail.env"
    assert_equal config.to_s, shell_output("#{bin}/cmail config path --config #{config}").strip
    refute_path_exists config
    output = shell_output("#{bin}/cmail doctor --offline --config #{config} 2>&1", 3)
    assert_match "configuration missing", output
    assert_match "cmail", shell_output("#{bin}/cmail completion bash")
    # cmail-app prints the same version as cmail; --version and --help open no window,
    # so they also pass without a display.
    assert_match "cmail-app #{version}", shell_output("#{bin}/cmail-app --version")
    assert_match "Usage: cmail-app", shell_output("#{bin}/cmail-app --help")
    system "codesign", "--verify", "--deep", "--strict", prefix/"cmail-app.app" if OS.mac?
  end
end
