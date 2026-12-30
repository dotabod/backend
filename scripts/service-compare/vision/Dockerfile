# The clips and hero portraits for the Vision comparison. The harness reads /media from this
# image and serves the files from its fakes.
FROM dotabod-compare/python-vision
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/*
COPY media.py /tmp/media.py
RUN python /tmp/media.py /media
