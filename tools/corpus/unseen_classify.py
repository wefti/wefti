# SPDX-License-Identifier: MIT OR Apache-2.0
"""Put a pool repository into one of the six public dashboard categories.

The classifier is a pure function of the repository name, GitHub topics,
description, and language byte shares. It reads a frozen keyword table. Each
keyword match adds the weight of its source: 3 for a topic, 2 for a part of
the repository name, and 1 for a description word. A C or C++ repository with
at least a quarter of its bytes in another language adds 4 to
"Multi-Language and Frameworks". The highest score wins. A tie goes to the
first category in TIE_ORDER, so a specific domain wins over the general
categories. A repository with no match is "unclassified".

Do not edit the table after a qualification run. CLASSIFIER_SHA256 records it
in the public commitment.
"""

from hashlib import sha256
import json
import re

CATEGORIES = (
    "Core C/C++ Libraries",
    "Networking, Crypto, and IPC",
    "Graphics, Audio, and Media",
    "Data, Math, and Compression",
    "Systems, Tooling, and Embedded",
    "Multi-Language and Frameworks",
)
CORE, NETWORK, MEDIA, DATA, SYSTEMS, MULTI = CATEGORIES
UNCLASSIFIED = "unclassified"
TIE_ORDER = (NETWORK, MEDIA, DATA, SYSTEMS, CORE, MULTI)
TOPIC_WEIGHT, NAME_WEIGHT, DESCRIPTION_WEIGHT = 3, 2, 1
LANGUAGE_WEIGHT = 4
FOREIGN_SHARE = 0.25
# Build, documentation, shader, and parser-generator languages of a C or C++ project.
NATIVE_LANGUAGES = frozenset({
    "Assembly", "Batchfile", "C", "C++", "CMake", "CSS", "Cuda", "Dockerfile", "GLSL", "HLSL",
    "HTML", "Lex", "Linker Script", "M4", "Makefile", "Meson", "Metal", "Objective-C",
    "Objective-C++", "PowerShell", "Ragel", "Roff", "Shell", "Starlark", "TeX", "Unix Assembly",
    "Yacc",
})
KEYWORDS = {
    CORE: frozenset("""
        algorithm algorithms allocator argparse argument-parser argument-parsing assertions atomic bdd
        bit-manipulation bitset c11 c89 c99 callbacks chrono cli command-line concurrency containers
        coroutine coroutines cpp11 cpp14 cpp17 cpp20 cpp23 cxx11 cxx14 cxx17 cxx20 data-structure
        data-structures datetime delegates dependency-injection error-handling event-system exceptions
        formatting fsm functional-programming garbage-collector generic-programming getopt guid
        hash-map hash-table hashmap hashtable header-only iterators lock-free lockfree log logger
        logging malloc memory-allocator memory-pool metaprogramming mock mocking modern-cpp
        multithreading printf ranges reflection signal-slot signals-slots single-header
        smart-pointers sorting standard-library state-machine stdlib stl string string-manipulation
        strings tdd template-metaprogramming templates test-framework testing thread-pool threading
        threadpool timezone type-erasure type-traits unicode unit-testing unittest utf-8 utf8 utilities
        utility utils uuid
    """.split()),
    NETWORK: frozenset("""
        aes amqp asio authentication bitcoin ble blockchain bluetooth boost-asio certificate
        certificates cipher ciphers client coap crypto cryptocurrency cryptographic cryptography
        curl curve25519 dbus decryption dns ecc ecdsa ed25519 elliptic-curve email encryption epoll
        ethereum event-loop firewall ftp grpc hmac http http-client http-server http2 http3 https imap
        inter-process-communication io-uring ipc ipsec json-rpc jwt kqueue libcurl libuv load-balancer
        lora lorawan mbedtls md5 message-broker message-queue messaging modbus mqtt nanomsg network
        network-programming networking networking-library nng oauth oauth2 openssl p2p packet
        packet-capture password pcap peer-to-peer pki post-quantum protocol protocols proxy pub-sub
        publish-subscribe pubsub quic reactor rest rest-api restful reverse-proxy rpc rsa security
        server sftp sha-256 sha1 sha256 sha3 shared-memory signature signatures sip smtp socket
        sockets ssh ssl tcp tcp-server tls tls13 tor torrent bittorrent udp voip vpn web-framework
        web-server webrtc webserver websocket websockets wireguard wolfssl x509 zero-knowledge zeromq
        zigbee zk-snark zkp zmq
    """.split()),
    MEDIA: frozenset("""
        2d 2d-graphics 3d 3d-graphics 3d-models aac animation ar audio audio-library audio-plugin
        audio-processing augmented-reality av1 avif camera canvas cad chart charts codec codecs
        computer-graphics computer-vision d3d11 d3d12 dear-imgui direct3d directx drawing dsp dx12
        emulation emulator exr fbx ffmpeg flac font fonts freetype game game-dev game-development
        game-engine gamedev gameboy gameengine games gif gles glfw glsl gltf godot gpu graphics gui
        gui-library h264 h265 harfbuzz heif hevc hlsl image image-manipulation image-processing images
        imaging imgui jpeg jpg lv2 media media-player mesh meshes metal midi mp3 multimedia music nes
        ogg opencv openexr opengl opengl-es openxr opus path-tracing pathtracer physics-engine
        pixel-art plot plotting png procedural-generation raylib ray-tracing raytracer raytracing
        render renderer rendering rendering-engine retro retrogaming rtsp scene-graph sdl sdl2 sdl3
        sfml shader shaders sound spir-v spirv sprite sprites streaming svg synth synthesizer terrain
        text-rendering tiff typography ui unity unity3d unreal unreal-engine user-interface vector-graphics
        video video-processing virtual-reality vision visualization data-visualization voxel voxels
        vp9 vr vst vst3 vulkan wav webcam webgpu webp wgpu widget widgets windowing xr
    """.split()),
    DATA: frozenset("""
        7z ai analytics archive archiver arbitrary-precision arrow artificial-intelligence astronomy
        astrophysics avro avx avx2 b-tree bigint big-integer bignum bioinformatics blas bloom-filter
        bson btree brotli bzip2 capnproto cap-n-proto cbor cfd chemistry compress compression
        compressor computational-geometry computational-physics csv cuda data-analysis
        data-compression data-science database databases dataframe db dbms decimal decompression
        deep-learning deflate deserialization eigen embedded-database fem fft finance finite-element
        flatbuffers floating-point full-text-search genomics geography geometry geospatial gguf gis
        graph-algorithms gzip hdf5 high-performance-computing hpc inference information-retrieval ini
        interpolation json json-parser key-value key-value-store kv-store kvstore lapack large-language-models
        lexer linear-algebra linear-programming llama llm llms lsm lsm-tree lz4 lzma machine-learning
        marshalling math mathematics maths matrices matrix messagepack ml molecular-dynamics mpi msgpack
        multiprecision mysql neon netcdf neural-network neural-networks nosql numeric numerical
        numerical-analysis numerical-methods numerics ode onnx opencl openmp optimization optimizer
        parallel-computing parquet parser parser-combinator parsers parsing pde peg physics postgres
        postgresql prng probability protobuf protocol-buffers quantitative-finance quantum
        quantum-computing random random-number-generator regex regular-expression regular-expressions
        rng scientific-computing search search-engine serialization serializer simd simulation
        simulations snappy solver solvers sparse sparse-matrix sql sqlite sqlite3 statistical
        statistics storage storage-engine sycl tar tensor tensors time-series timeseries tokenizer toml
        trading transformer transformers triangulation vector-database xml xml-parser xz yaml zip
        zlib zstandard zstd
    """.split()),
    SYSTEMS: frozenset("""
        3d-printer 3d-printing android-ndk ardupilot arduino arm assembler assembly automotive autopilot
        avr bare-metal baremetal benchmark benchmarking bios bootloader build-system build-tool
        build-tools can-bus canbus clang cli-tool cnc code-analysis code-editor code-formatter
        command-line-tool compiler compilers console container-runtime cortex-m daemon debugger
        debugging decompiler desktop-environment dev-tools developer-tools device-driver devtools
        disassembler docker driver drivers drone drones editor embedded embedded-systems emacs
        esp-idf esp32 esp8266 exploit file-system filesystem firmware firmware-update flight-controller
        formatter fpga fuse fuzzer fuzzing gcc gdb gps gpio hardware ham-radio hypervisor i2c ide
        init-system instrumentation internet-of-things interpreter interpreters iot jit jit-compiler kernel
        language-server language-server-protocol lint linter linux-kernel lldb llvm lsp malware-analysis
        mcu memory-leak metrics microcontroller microcontrollers monitoring neovim nrf52 nuttx
        observability oci operating-system operating-systems os osdev ota package-manager pentest plc
        profiler profiling px4 radio raspberry-pi raspberrypi reverse-engineering riscv risc-v robot
        robotics ros ros2 rp2040 rtos sanitizer scheduler sdr sensor sensors serial serial-port shell
        software-defined-radio spi static-analysis static-analyzer stm32 system-monitor systemd
        systems-programming terminal terminal-emulator text-editor tool tooling tools tracing tui uart
        uav uefi usb valgrind verilog vhdl vim virtual-machine virtualization vm wayland window-manager
        x11 zephyr freertos binary-analysis
    """.split()),
    MULTI: frozenset("""
        android app-framework application-framework binding bindings c-sharp cross-language csharp
        cython dart dotnet electron emscripten ffi flutter fortran framework frameworks golang gtk gtk3
        gtk4 haskell ios java javascript jni js julia kotlin language-bindings lua luajit matlab mobile
        napi nanobind nim node-addon nodejs ocaml octave perl php plugin plugin-framework plugins
        polyglot programming-language pybind11 python python-bindings python-library python3 qml qt
        qt5 qt6 react-native rstats ruby rust rust-lang scripting scripting-engine scripting-language
        sdk swift swig typescript wasm webassembly webview wrapper wrappers wxwidgets zig
    """.split()),
}
CLASSIFIER_SHA256 = sha256(json.dumps({
    "categories": CATEGORIES, "tie_order": TIE_ORDER,
    "weights": [TOPIC_WEIGHT, NAME_WEIGHT, DESCRIPTION_WEIGHT, LANGUAGE_WEIGHT],
    "foreign_share": FOREIGN_SHARE, "native_languages": sorted(NATIVE_LANGUAGES),
    "keywords": {category: sorted(words) for category, words in KEYWORDS.items()},
}, sort_keys=True).encode()).hexdigest()
WORD = re.compile(r"[a-z0-9+#]+(?:-[a-z0-9+#]+)*")


def tokens(texts):
    """Return the lower-case words of the texts and the parts of each hyphenated word."""
    words = set()
    for text in texts:
        for word in WORD.findall(text.lower()):
            words.add(word)
            words.update(word.split("-"))
    return words


def classify(entry):
    """Return the public category of one pool entry, or UNCLASSIFIED."""
    repository = entry["name"].split("/")[-1].lower()
    sources = (
        (TOPIC_WEIGHT, tokens(entry.get("topics") or ())),
        (NAME_WEIGHT, tokens(re.split(r"[-_.]", repository)) | {repository}),
        (DESCRIPTION_WEIGHT, tokens((entry.get("description") or "",))),
    )
    scores = {category: sum(weight * len(words & KEYWORDS[category]) for weight, words in sources)
              for category in CATEGORIES}
    languages = entry.get("languages") or {}
    if sum(share for name, share in languages.items() if name not in NATIVE_LANGUAGES) >= FOREIGN_SHARE:
        scores[MULTI] += LANGUAGE_WEIGHT
    best = max(TIE_ORDER, key=lambda category: (scores[category], -TIE_ORDER.index(category)))
    return best if scores[best] else UNCLASSIFIED
