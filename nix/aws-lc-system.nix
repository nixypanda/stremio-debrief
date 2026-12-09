{ pkgs }:

pkgs.runCommand "aws-lc-system" { } ''
  mkdir -p $out/include $out/share/rust
  ln -s ${pkgs.aws-lc.dev}/include/aws-lc/openssl $out/include/openssl
  ln -s ${pkgs.aws-lc}/lib $out/lib
  ln -s ${pkgs.aws-lc.dev}/share/rust/aws_lc_bindings.rs $out/share/rust/
''
