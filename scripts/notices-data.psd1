# What scripts/make-notices.ps1 cannot learn from `cargo metadata`:
# packages that ship no license file, license choices, notes, and the
# notices for code and data that came into Velor without being a Cargo
# package of its own. Every statement here was checked against the files
# it names (paths below a package are relative to its folder in the Cargo
# registry, ~\.cargo\registry\src\...; other paths to the repository root).
#
# After editing: .\scripts\make-notices.ps1 (it rewrites
# packaging\THIRD-PARTY-NOTICES.txt, which Velor.exe embeds).
@{
    # A package that ships no license file is listed under the standard text
    # of its license; when its expression offers a choice, the first of
    # these it names.
    Preferred     = @('MIT', 'Apache-2.0', 'BSL-1.0', 'BSD-3-Clause', 'BSD-2-Clause', 'ISC', 'Zlib')

    # Where the standard texts come from: another package's license file.
    # `Holder`: a regular expression for that file's own copyright line,
    # which is replaced by the copyright line of the package the text is
    # used for; without `Holder` (texts without a copyright line of their
    # own) that line is put above the text.
    StandardTexts = @{
        'MIT'          = @{ Package = 'log'; File = 'LICENSE-MIT'; Holder = '^Copyright \(c\) .*$' }
        'Apache-2.0'   = @{ Package = 'hayro'; File = 'LICENSE-APACHE' }
        'BSL-1.0'      = @{ Package = 'error-code'; File = 'LICENSE' }
        'BSD-3-Clause' = @{ Package = 'alloc-no-stdlib'; File = 'LICENSE'; Holder = '^Copyright \(c\) .*$' }
        'BSD-2-Clause' = @{ Package = 'zerocopy'; File = 'LICENSE-BSD'; Holder = '^Copyright .*$' }
    }

    # Packages (name and version) that ship no LICENSE*/COPYING*/NOTICE*
    # file. Their copyright line is "Copyright (c) <authors in Cargo.toml>"
    # unless `Copyright` gives the one their sources state. The generator
    # warns about a package without license files that is not listed here
    # (check it, then add it) and about an entry no longer needed.
    NoLicenseFile = @{
        # Holder as in the packages' source headers ("Copyright 2021 The
        # AccessKit Authors. All rights reserved."; Cargo.toml says "The
        # AccessKit contributors").
        'accesskit 0.25.2'            = @{ Copyright = 'Copyright (c) The AccessKit Authors' }
        'accesskit_consumer 0.39.2'   = @{ Copyright = 'Copyright (c) The AccessKit Authors' }
        'accesskit_windows 0.35.2'    = @{ Copyright = 'Copyright (c) The AccessKit Authors' }
        'accesskit_winit 0.34.2'      = @{ Copyright = 'Copyright (c) The AccessKit Authors' }
        'alloc-stdlib 0.2.4'          = @{}
        'clipboard-win 5.4.3'         = @{}
        'ecolor 0.37.0'               = @{}
        'egui 0.37.0'                 = @{}
        'egui-wgpu 0.37.0'            = @{}
        'egui-winit 0.37.0'           = @{}
        'emath 0.37.0'                = @{}
        'epaint 0.37.0'               = @{}
        # The crate's code; its fonts are under "Fonts built into Velor".
        'epaint_default_fonts 0.37.0' = @{ Use = 'MIT' }
        'profiling 1.0.18'            = @{}
        'spirv 0.4.0+sdk-1.4.341.0'   = @{}
        'svg_fmt 0.4.5'               = @{}
    }

    # License files left out: options of a choice Velor does not use.
    Exclude       = @{
        'self_cell' = @('LICENSE-GPLv2')
    }

    # A line shown with a package.
    Notes         = @{
        'self_cell'       = 'Used under Apache-2.0. The GPL-2.0-only option is not used (its text is left out).'
        'hayro-font'      = 'Modified copy (vendor/hayro-font, see "Modified components").'
        'hayro-interpret' = 'Modified copy (vendor/hayro-interpret, see "Modified components").'
        'hayro-syntax'    = 'Modified copy (vendor/hayro-syntax, see "Modified components").'
        'vello'           = 'Modified copy (vendor/vello, see "Modified components").'
        'wgpu-hal'        = 'Modified copy (vendor/wgpu-hal, see "Modified components").'
    }

    # The "Additional notices" part, in this order. `Texts`: license texts
    # that go with a section, each from a package file (`Package`, `File`,
    # optionally only `Lines` 'from-to' with a leading `Strip` removed), a
    # file of the repository (`Path`), or a standard text (`Standard`, with
    # `Copyright`). `Feature` ('package/feature'): the item is built into
    # Velor only with that Cargo feature; the generator says whether it is.
    Sections      = @(
        @{
            Title = 'Fonts built into Velor'
            Text  = @'
The text of Velor's own windows is drawn with Manrope (Manrope.ttf and
Manrope-ext.ttf in crates/pdfrust-app/assets/fonts), Copyright 2019 The
Manrope Project Authors (https://github.com/googlefonts/manrope), SIL Open
Font License 1.1. The files are modified: split into two subsets, with
figures of equal width and without the other typographic features.

Characters Manrope lacks come from Segoe UI where Windows has it, then
from egui's default fonts (package epaint_default_fonts 0.37.0, folder
fonts/), which are compiled into Velor.exe:

  * Ubuntu Light (Ubuntu-Light.ttf). Copyright 2011 Canonical Ltd.
    Licensed under the Ubuntu Font Licence 1.0.
  * Hack Regular (Hack-Regular.ttf), the monospaced font. Copyright (c)
    2018 Source Foundry Authors, MIT License; based on Bitstream Vera Sans
    Mono, Copyright (c) 2003 by Bitstream, Inc., Bitstream Vera License;
    DejaVu changes committed to the public domain.
  * egui-icons (egui-icons.ttf): five glyphs of emoji-icon-font,
    Copyright (c) 2014 John Slegers, MIT License.

The package also has Noto Emoji (NotoEmoji-Regular.ttf, Copyright 2013
Google Inc., SIL Open Font License 1.1) and the complete emoji-icon-font,
built in only with its feature monochrome_emoji_fonts; their licenses are
listed too.
'@
            Texts = @(
                @{ Title = 'SIL Open Font License 1.1 (Manrope)'; Path = 'crates/pdfrust-app/assets/fonts/OFL.txt' }
                @{ Title = 'Ubuntu Font Licence 1.0 (Ubuntu Light)'; Package = 'epaint_default_fonts'; File = 'fonts/UFL.txt' }
                @{ Title = 'Hack: MIT License and Bitstream Vera License'; Package = 'epaint_default_fonts'; File = 'fonts/Hack-Regular.txt' }
                @{ Title = 'egui-icons (subset of emoji-icon-font)'; Package = 'epaint_default_fonts'; File = 'fonts/egui-icons.txt' }
                @{ Title = 'emoji-icon-font: MIT License'; Package = 'epaint_default_fonts'; File = 'fonts/emoji-icon-font-mit-license.txt' }
                @{ Title = 'SIL Open Font License 1.1 (Noto Emoji)'; Package = 'epaint_default_fonts'; File = 'fonts/OFL.txt'; Feature = 'epaint_default_fonts/monochrome_emoji_fonts' }
            )
        }
        @{
            Title = 'Modified components'
            Text  = @'
hayro-font 0.5.0, hayro-interpret 0.9.0 and hayro-syntax 0.9.0 (Copyright
(c) The Hayro Authors, Apache-2.0 OR MIT, https://github.com/LaurenzV/hayro)
are built from modified copies in the Velor source tree (vendor/). The
changes (performance work, colour management and prepress additions, font
fallback, annotation appearances, hardening and fixes) are marked
"pdfrust:" in the changed source files and listed in each copy's
README.pdfrust.md. The license texts are those of the unmodified packages
(see "Components").

vello 0.12.0 (Copyright (c) the Vello Authors, Apache-2.0 OR MIT,
https://github.com/linebender/vello) and wgpu-hal 30.0.2 (Copyright (c) The
gfx-rs developers, MIT OR Apache-2.0, https://github.com/gfx-rs/wgpu) are
built from modified copies too (smaller working buffers; compiled DirectX 12
shaders kept on disk), marked and listed the same way.
'@
        }
        @{
            Title = 'Standard 14 PDF fonts (PDFium / Foxit)'
            Text  = @'
The substitute fonts for the 14 standard PDF fonts (FoxitSans, FoxitSerif,
FoxitFixed, FoxitSymbol, FoxitDingbats and their styles: the .pfb files in
vendor/hayro-font/assets, built in through hayro-font's feature
embed-fonts) were extracted from PDFium. Copyright 2014 PDFium Authors.
All rights reserved. Original code copyright 2014 Foxit Software Inc.
(http://www.foxitsoftware.com).
'@
            Texts = @(
                @{ Title = 'PDFium license (BSD-3-Clause), vendor/hayro-font/assets/LICENSE_FOXIT'; Path = 'vendor/hayro-font/assets/LICENSE_FOXIT' }
            )
        }
        @{
            Title = 'Adobe CMaps'
            Text  = @'
The CMap resources for CJK text (hayro-cmap 0.1.1, assets/cmaps.brotli,
built in through its feature embed-cmaps) are generated from Adobe's CMap
resources. Copyright 1990-2023 Adobe. All rights reserved.
'@
            Texts = @(
                @{ Title = 'Adobe CMap resources license (BSD-3-Clause)'; Package = 'hayro-cmap'; File = 'assets/LICENSE.txt' }
            )
        }
        @{
            Title = 'pdf.js'
            Text  = @'
Portions of Velor are ported from pdf.js (https://github.com/mozilla/pdf.js,
Mozilla), licensed under the Apache License 2.0: in hayro-syntax, the
decryption code (src/crypto: AES, MD5, RC4, SHA-256, SHA-384, SHA-512, from
pdf.js src/core/crypto.js and calculate_*.js) and part of the Flate decoder
(the fallback decoder in src/filter/lzw_flate.rs, from flate_stream.js);
and Velor's own copies of that crypto code in crates/pdfrust-annot/src/
crypto (aes.rs, md5.rs, rc4.rs, sha256.rs, sha384.rs, sha512.rs: copied
from hayro-syntax 0.9, tests removed).
'@
            Texts = @(
                @{ Title = 'Apache License 2.0'; Standard = 'Apache-2.0'; Copyright = '' }
            )
        }
        @{
            Title = 'Apache PDFBox'
            Text  = @'
The list of PDF dictionary keys in hayro-syntax (src/object/dict.rs, module
keys) is copied and adapted from Apache PDFBox (https://pdfbox.apache.org/),
licensed under the Apache License 2.0.

This product includes software developed at
The Apache Software Foundation (http://www.apache.org/).
'@
            Texts = @(
                @{ Title = 'Apache License 2.0'; Standard = 'Apache-2.0'; Copyright = '' }
            )
        }
        @{
            Title = 'Independent JPEG Group'
            Text  = @'
This software is based in part on the work of the Independent JPEG Group.

(Velor's JPEG encoder, crates/pdfrust-edit/src/jpeg_enc.rs, uses the IJG
quality scaling and an integer AAN forward DCT in the manner of libjpeg's
jfdctfst.c.)
'@
        }
        @{
            Title = 'Adobe Glyph List'
            Text  = @'
Glyph names are mapped to Unicode with the Adobe Glyph List
(https://github.com/adobe-type-tools/agl-aglfn), the table in hayro-font's
src/generated/glyph_names.rs. Copyright 2002-2019 Adobe
(http://www.adobe.com/). (read-fonts carries its own copy, compiled in
only with its feature agl, which is off; its data/glyphlist.txt is where
the license text below is taken from.)
'@
            Texts = @(
                @{ Title = 'Adobe Glyph List license (BSD-3-Clause)'; Package = 'read-fonts'; File = 'data/glyphlist.txt'; Lines = '2-33'; Strip = '#' }
            )
        }
        @{
            Title = 'Adobe Core14 font metrics'
            Text  = @'
The glyph widths of the 14 standard PDF fonts (crates/pdfrust-annot/src/
afm.rs, and hayro-font's src/generated/metrics.rs it was generated from)
are taken from Adobe's Core14 AFM files (Adobe Font Metrics for Courier,
Helvetica, Times, Symbol and ZapfDingbats). Copyright (c) Adobe Systems
Incorporated. All Rights Reserved. Adobe's terms for these files allow
them to be used, copied and distributed for any purpose and without
charge, with or without modification, provided that all copyright notices
are retained and modifications are noted; only the widths are used here,
not the AFM files themselves.
'@
        }
        @{
            Title = 'OpenJPEG'
            Text  = @'
Parts of the JPEG 2000 decoder hayro-jpeg2000 0.5.0 are adapted from
OpenJPEG (https://github.com/uclouvain/openjpeg, BSD-2-Clause): the fast
path of the bit-plane decoder (src/j2c/bitplane.rs) and the CIELab range
computation (src/lib.rs).
'@
            Texts = @(
                @{ Title = 'OpenJPEG license (BSD-2-Clause)'; Standard = 'BSD-2-Clause'; Copyright = 'Copyright (c) the OpenJPEG authors and contributors' }
            )
        }
        @{
            Title = 'Chromium (AccessKit)'
            Text  = @'
AccessKit (accesskit 0.25.2, accesskit_consumer 0.39.2, accesskit_windows
0.35.2), which makes Velor's interface readable by screen readers, contains
code derived from Chromium's accessibility abstraction: "Copyright 2018
The Chromium Authors. All rights reserved." and "Copyright 2021 The
Chromium Authors. All rights reserved.", under a BSD-style license (the
packages refer to a LICENSE.chromium file they do not ship).
'@
            Texts = @(
                @{ Title = 'Chromium license (BSD-3-Clause)'; Standard = 'BSD-3-Clause'; Copyright = 'Copyright 2018, 2021 The Chromium Authors.' }
            )
        }
        @{
            Title = 'ICC profiles (CC0-1.0)'
            Text  = @'
Built-in colour profiles, all under CC0 1.0 Universal (no attribution
required; listed for information):

  * CGATS001Compat-v2-micro.icc (CMYK), from
    https://github.com/saucecontrol/Compact-ICC-Profiles; in
    vendor/hayro-interpret/assets and in hayro-jpeg2000's assets/.
  * LAB.icc, generated with LittleCMS 2; in the same two folders.
  * ProPhoto-v2-micro.icc, from the same collection; in hayro-jpeg2000's
    assets/.
'@
        }
        @{
            Title = 'License choices'
            Text  = @'
Where a component is offered under a choice of licenses ("A OR B"), Velor
uses it under any one of them, and the license files the component ships
are all reproduced, with one exception: self_cell 1.3.0 (Apache-2.0 OR
GPL-2.0-only) is used under Apache-2.0 only.
'@
        }
    )
}
