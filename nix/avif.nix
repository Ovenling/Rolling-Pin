# Same SONAME as the application links against, with only the decoder we use.
{
  libavif,
  dav1d,
  cmake,
  pkg-config,
}:
libavif.overrideAttrs {
  pname = "libavif-dav1d";
  nativeBuildInputs = [
    cmake
    pkg-config
  ];
  buildInputs = [ ];
  propagatedBuildInputs = [ dav1d ];
  cmakeFlags = [
    "-DBUILD_SHARED_LIBS=ON"
    "-DAVIF_CODEC_DAV1D=SYSTEM"
    "-DAVIF_CODEC_AOM=OFF"
    "-DAVIF_LIBYUV=OFF"
    "-DAVIF_LIBSHARPYUV=OFF"
    "-DAVIF_LIBXML2=OFF"
    "-DAVIF_BUILD_APPS=OFF"
    "-DAVIF_BUILD_GDK_PIXBUF=OFF"
    "-DAVIF_BUILD_TESTS=OFF"
  ];
  # The upstream package's patches, tools and tests all use the disabled features.
  postPatch = "";
  postInstall = "";
  doCheck = false;
  env = { };
}
