# Fallback fonts for drawing text

`KeraniFallbackSans-Regular.ttf` and `KeraniFallbackSans-Bold.ttf` draw text
whose font is not embedded in the PDF (src/raster). They are subsets of
Liberation Sans 2 (Regular, Bold; metric-compatible with Arial and Helvetica),
cut to Latin, Greek, punctuation, arrows, math and technical symbols with
fontTools, and renamed because "Liberation" is a Reserved Font Name.

License: SIL Open Font License 1.1, see `OFL.txt` (copyright Google
Corporation 2010, Red Hat, Inc. 2012).
