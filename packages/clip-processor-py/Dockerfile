FROM python:3.12-slim-bookworm

# Install system dependencies including tesseract-ocr
RUN apt-get update && \
  apt-get install -y --no-install-recommends \
  tesseract-ocr \
  tesseract-ocr-eng \
  tesseract-ocr-rus \
  curl \
  libgl1 \
  libglib2.0-0 \
  postgresql-client \
  libpq-dev \
  gcc \
  python3-dev \
  && rm -rf /var/lib/apt/lists/*

# The OCR inputs are tiny single-line crops. Avoid a team of OpenMP workers
# in each Tesseract process when several clips are in flight.
ENV OMP_THREAD_LIMIT=1

# Set working directory
WORKDIR /app

# Install third-party dependencies from the pinned list alone, before any source is
# copied in. This layer then only rebuilds when requirements.txt changes, so a
# source-only deploy reuses it instead of re-downloading ~40s of wheels (opencv alone is
# 42MB). Coolify has killed a build partway through that download.
COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt

# The editable install uses the same dependency pins as the cached layer above.
COPY setup.py MANIFEST.in ./
COPY src/ ./src/
RUN pip install --no-cache-dir --no-deps -e . && pip check

# Copy the rest of the application code
COPY . ./

# Create necessary directories (if they don't already exist)
RUN mkdir -p temp assets

# Create a simple entrypoint script
RUN echo '#!/bin/bash\n\
  # The API refreshes assets once, before loading the portrait templates.\n\
  exec gunicorn --bind 0.0.0.0:${PORT:-5000} --workers 1 --threads 4 --timeout 300 src.api_server:app\n\
  ' > /app/entrypoint.sh && chmod +x /app/entrypoint.sh

# Expose the port the app runs on
EXPOSE 5000

# Set environment variables
ENV PYTHONUNBUFFERED=1
ENV PYTHONPATH=/app:/app/src
ENV PORT=5000
ENV MAX_CONCURRENT_WORKERS=1
ENV QUEUE_POLLING_INTERVAL=1

# Run the entrypoint script
CMD ["/app/entrypoint.sh"]
