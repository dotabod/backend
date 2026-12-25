#!/usr/bin/env python3
"""
PostgreSQL Client for Dota 2 Hero Detection API

This module provides a client for interacting with the PostgreSQL database
to cache and retrieve clip processing results.
"""

import os
import json
import logging
import threading
from datetime import datetime, timedelta
from typing import Dict, Any, Optional, List, Tuple
import traceback
import psycopg2
from psycopg2.pool import ThreadedConnectionPool
from psycopg2.extensions import parse_dsn
from psycopg2.extras import RealDictCursor
import uuid
import statistics

# Configure logging
log_dir = os.path.join(os.path.dirname(__file__), 'logs')
os.makedirs(log_dir, exist_ok=True)
log_file = os.path.join(log_dir, 'postgresql_client.log')
logging.basicConfig(
    force=True,
    level=getattr(logging, os.environ.get("LOG_LEVEL", "INFO").upper(), logging.INFO),
    format='%(asctime)s - %(name)s - %(levelname)s - %(message)s',
    handlers=[
        logging.StreamHandler(),
        logging.FileHandler(log_file, mode='a')
    ]
)
logger = logging.getLogger(__name__)

MAX_CONNECTIONS = 10
# Calls overlap and nest, so several connections stay open between them.
MAX_IDLE_CONNECTIONS = 8
# Without a limit, a server that accepts but never answers blocks the queue forever.
CONNECT_TIMEOUT_SECONDS = 5


def describe_connection_error(error):
    """Describe a failed connection. For a malformed URL, psycopg2 quotes parts of the password."""
    message = str(error)
    if message.startswith('connection to server'):
        return message
    return type(error).__name__


class PostgresClient:
    """Client for interacting with PostgreSQL database."""

    def __init__(self):
        """Initialize the PostgreSQL client."""
        self.database_url = os.environ.get('DATABASE_URL')
        if not self.database_url:
            # Default connection string for local development
            self.database_url = "postgresql://postgres:postgres@localhost:5439/clip_processor"

        self.results_table = "clip_results"
        self.queue_table = "processing_queue"
        self._initialized = False
        self._connection_pool = None
        self._pool_lock = threading.Lock()

        logger.info("Initialized PostgreSQL client")

    def _get_pool(self):
        """Create the pool on first use. Connections open only when they are needed."""
        with self._pool_lock:
            if not self._connection_pool:
                # A connect_timeout in DATABASE_URL wins over the default.
                settings = {'connect_timeout': CONNECT_TIMEOUT_SECONDS, **parse_dsn(self.database_url)}
                pool = ThreadedConnectionPool(0, MAX_CONNECTIONS, **settings)
                # The constructor opens minconn connections at once. After that, psycopg2
                # only uses minconn as the number of returned connections to keep open.
                pool.minconn = MAX_IDLE_CONNECTIONS
                self._connection_pool = pool
            return self._connection_pool

    def _get_connection(self):
        """Get a working connection from the pool, or None."""
        try:
            pool = self._get_pool()
            # A database restart kills every idle connection, so discard until one works.
            for _ in range(MAX_CONNECTIONS + 1):
                conn = pool.getconn()
                try:
                    cursor = conn.cursor()
                    cursor.execute("SELECT 1")
                    cursor.close()
                    return conn
                except Exception as e:
                    logger.warning(f"Connection validation failed, getting new connection: {str(e)}")
                    pool.putconn(conn, close=True)
            logger.error("No working database connection after replacing every idle one")
            return None
        except Exception as e:
            logger.error(f"Error getting connection from pool: {describe_connection_error(e)}")
            return None

    def _return_connection(self, conn):
        """Return a connection to the pool, which rolls back any open transaction."""
        if self._connection_pool and conn:
            try:
                self._connection_pool.putconn(conn)
            except psycopg2.Error as e:
                # The rollback failed, and psycopg2 still counts the connection as in use.
                logger.warning(f"Discarding connection that could not be reset: {str(e)}")
                self._connection_pool.putconn(conn, close=True)

    def _test_connection(self) -> bool:
        """Test the connection to PostgreSQL."""
        conn = None
        try:
            conn = self._get_connection()
            if conn:
                cursor = conn.cursor()
                cursor.execute("SELECT 1")
                cursor.close()
                logger.info("PostgreSQL connection test successful")
                return True
            else:
                logger.error("Failed to connect to PostgreSQL")
                return False
        except Exception as e:
            logger.error(f"Error connecting to PostgreSQL: {str(e)}")
            return False
        finally:
            if conn:
                self._return_connection(conn)

    def initialize(self) -> bool:
        """Initialize the database and create tables if needed."""
        if self._initialized:
            return True

        conn = None
        try:
            # Test the connection first
            if not self._test_connection():
                logger.error("Failed to connect to PostgreSQL")
                return False

            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for initialization")
                return False
            cursor = conn.cursor()

            # Create the results table if it doesn't exist
            create_results_table_sql = f"""
            CREATE TABLE IF NOT EXISTS {self.results_table} (
                id SERIAL PRIMARY KEY,
                clip_id TEXT UNIQUE NOT NULL,
                clip_url TEXT NOT NULL,
                results JSONB NOT NULL,
                processed_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                processing_time_seconds FLOAT
            );
            """
            cursor.execute(create_results_table_sql)

            # Create the queue table if it doesn't exist
            create_queue_table_sql = f"""
            CREATE TABLE IF NOT EXISTS {self.queue_table} (
                id SERIAL PRIMARY KEY,
                request_id TEXT UNIQUE NOT NULL,
                clip_id TEXT,
                clip_url TEXT,
                stream_username TEXT,
                num_frames INTEGER DEFAULT 3,
                debug BOOLEAN DEFAULT FALSE,
                force BOOLEAN DEFAULT FALSE,
                include_image BOOLEAN DEFAULT TRUE,
                request_type TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TIMESTAMP NOT NULL,
                started_at TIMESTAMP,
                completed_at TIMESTAMP,
                position INTEGER,
                estimated_completion_time TIMESTAMP,
                estimated_wait_seconds INTEGER,
                result_id TEXT
            );
            """
            cursor.execute(create_queue_table_sql)

            # Ensure new columns exist on results and queue tables (idempotent)
            try:
                cursor.execute(f"ALTER TABLE {self.results_table} ADD COLUMN IF NOT EXISTS match_id TEXT")
            except Exception:
                pass
            try:
                cursor.execute(f"ALTER TABLE {self.queue_table} ADD COLUMN IF NOT EXISTS match_id TEXT")
            except Exception:
                pass
            try:
                cursor.execute(f"ALTER TABLE {self.queue_table} ADD COLUMN IF NOT EXISTS only_draft BOOLEAN DEFAULT FALSE")
            except Exception:
                pass
            # Retry bookkeeping: re-queue transient failures (e.g. Twitch GQL not
            # ready) instead of dropping the only chance to read the roster.
            try:
                cursor.execute(f"ALTER TABLE {self.queue_table} ADD COLUMN IF NOT EXISTS retry_count INTEGER DEFAULT 0")
            except Exception:
                pass
            try:
                cursor.execute(f"ALTER TABLE {self.queue_table} ADD COLUMN IF NOT EXISTS not_before TIMESTAMP")
            except Exception:
                pass
            # Classify why a row failed so the auto-sweep can retry transient
            # Twitch breakages (GQL hash rotation, CloudFront 404s) without also
            # re-running decode crashes or no-players-detected payloads.
            try:
                cursor.execute(f"ALTER TABLE {self.queue_table} ADD COLUMN IF NOT EXISTS failure_reason TEXT")
            except Exception:
                pass

            # Create an index on clip_id for faster lookups
            create_clip_index_sql = f"""
            CREATE INDEX IF NOT EXISTS idx_{self.results_table}_clip_id
            ON {self.results_table} (clip_id);
            """
            cursor.execute(create_clip_index_sql)

            # Index on match_id for faster lookups
            try:
                cursor.execute(f"CREATE INDEX IF NOT EXISTS idx_{self.results_table}_match_id ON {self.results_table} (match_id)")
            except Exception:
                pass
            try:
                cursor.execute(f"CREATE INDEX IF NOT EXISTS idx_{self.queue_table}_match_id ON {self.queue_table} (match_id)")
            except Exception:
                pass

            # Create indices for the queue table
            create_queue_indices_sql = [
                f"CREATE INDEX IF NOT EXISTS idx_{self.queue_table}_request_id ON {self.queue_table} (request_id);",
                f"CREATE INDEX IF NOT EXISTS idx_{self.queue_table}_status ON {self.queue_table} (status);",
                f"CREATE INDEX IF NOT EXISTS idx_{self.queue_table}_position ON {self.queue_table} (position);",
                f"CREATE INDEX IF NOT EXISTS idx_{self.queue_table}_not_before ON {self.queue_table} (not_before);"
            ]
            for sql in create_queue_indices_sql:
                cursor.execute(sql)

            conn.commit()
            cursor.close()

            self._initialized = True
            logger.info("PostgreSQL client initialized successfully")
            return True
        except Exception as e:
            logger.error(f"Error initializing PostgreSQL: {str(e)}")
            if conn:
                conn.rollback()
            return False
        finally:
            if conn:
                self._return_connection(conn)

    def get_clip_result(self, clip_id: str) -> Optional[Dict[str, Any]]:
        """
        Get cached result for a clip_id if it exists.

        Args:
            clip_id: The Twitch clip ID

        Returns:
            The cached results if found, None otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't fetch clip result")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for fetching clip result")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            # Query for the clip by ID
            query = f"""
            SELECT results FROM {self.results_table}
            WHERE clip_id = %s
            ORDER BY processed_at DESC
            LIMIT 1
            """

            cursor.execute(query, (clip_id,))
            row = cursor.fetchone()
            cursor.close()

            if row:
                logger.info(f"Found cached result for clip ID: {clip_id}")
                return row['results']
            else:
                logger.debug(f"No cached result found for clip ID: {clip_id}")
                return None

        except Exception as e:
            logger.error(f"Error getting clip result: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    @staticmethod
    def _merge_hero_slots(results_list: list) -> list:
        """Merge heroes across multiple non-draft results, one winner per slot.

        For each (team, position) slot, keep the hero with the highest match_score
        across all results; on a tie prefer an in-game detection (cleaner top bar).

        player_name and rank are filled separately from the highest-scoring
        detection that actually has them, independent of which detection wins the
        hero identity. A clip can read a clean hero portrait yet miss the name (e.g.
        the in-game bar skips name OCR entirely), so the slot winner often lacks a
        name another clip captured; without this, that name is silently discarded.
        Returns heroes sorted by team then position.
        """
        best: Dict[Any, tuple] = {}
        # Per slot, the highest-scoring detection that supplied each side field.
        best_name: Dict[Any, tuple] = {}
        best_rank: Dict[Any, tuple] = {}
        for res in results_list:
            if not isinstance(res, dict):
                continue
            is_in_game = res.get('detection_source') == 'in_game'
            for hero in res.get('heroes') or []:
                team = hero.get('team')
                position = hero.get('position')
                if team is None or position is None:
                    continue
                score = hero.get('match_score') or 0
                key = (team, position)
                current = best.get(key)
                if (current is None
                        or score > current[0]
                        or (score == current[0] and is_in_game and not current[1])):
                    best[key] = (score, is_in_game, hero)
                name = hero.get('player_name')
                if name and (key not in best_name or score > best_name[key][0]):
                    best_name[key] = (score, name)
                rank = hero.get('rank')
                if rank is not None and (key not in best_rank or score > best_rank[key][0]):
                    best_rank[key] = (score, rank)
        merged = []
        for key, entry in best.items():
            hero = dict(entry[2])
            if not hero.get('player_name') and key in best_name:
                hero['player_name'] = best_name[key][1]
            if hero.get('rank') is None and key in best_rank:
                hero['rank'] = best_rank[key][1]
            merged.append(hero)
        merged.sort(key=lambda h: (h.get('team') == 'Dire', h.get('position', 0)))
        return merged

    @staticmethod
    def _players_from_heroes(heroes: list) -> list:
        """Rebuild the user-facing players[] view from merged heroes[]."""
        players = []
        for hero in heroes:
            player = {
                'position': (hero.get('position') or 0) + 1,
                'team': hero.get('team'),
                'hero': hero.get('hero_localized_name'),
                'hero_id': hero.get('hero_id'),
            }
            if 'rank' in hero:
                player['rank'] = hero['rank']
            if 'player_name' in hero:
                player['player_name'] = hero['player_name']
            if hero.get('low_confidence'):
                player['low_confidence'] = True
            players.append(player)
        return players

    def get_clip_result_by_match_id(self, match_id: str) -> Optional[Dict[str, Any]]:
        """
        Get cached result for a match_id if it exists.

        Args:
            match_id: The Dota 2 match ID

        Returns:
            The cached results if found, None otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't fetch clip result by match ID")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for fetching clip result by match ID")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            # Fetch ALL non-draft results for the match (newest first) and merge them
            # per hero slot by confidence, so a higher-confidence detection (e.g. the
            # in-game top-bar clip) overrides a weaker pre-game one and partial clips
            # fill each other's gaps.
            query = f"""
            SELECT clip_id, clip_url, results FROM {self.results_table}
            WHERE match_id = %s
              AND COALESCE((results->>'is_draft')::boolean, FALSE) = FALSE
            ORDER BY processed_at DESC
            """

            cursor.execute(query, (match_id,))
            rows = cursor.fetchall()

            if rows:
                # Base the response on the most recent row (non-hero fields, image, ids).
                base = rows[0]
                result = base['results'] if isinstance(base['results'], dict) else {}
                result['clip_id'] = base['clip_id']
                result['clip_url'] = base['clip_url']

                # Override heroes/players with the per-slot highest-confidence merge.
                merged_heroes = self._merge_hero_slots([r['results'] for r in rows])
                if merged_heroes:
                    result['heroes'] = merged_heroes
                    result['players'] = self._players_from_heroes(merged_heroes)

                # Also attach latest draft info if available
                try:
                    draft = self.get_latest_draft_for_match(match_id)
                    if draft:
                        result.setdefault('draft_info', {})
                        for key in ('captains', 'draft_lane_names', 'draft_player_order', 'is_draft'):
                            if key in draft:
                                result['draft_info'][key] = draft[key]
                except Exception:
                    pass

                cursor.close()
                return result
            else:
                # Fallback: return latest draft-only result if no non-draft exists
                query = f"""
                SELECT clip_id, clip_url, results FROM {self.results_table}
                WHERE match_id = %s
                  AND COALESCE((results->>'is_draft')::boolean, FALSE) = TRUE
                ORDER BY processed_at DESC
                LIMIT 1
                """
                cursor.execute(query, (match_id,))
                draft_row = cursor.fetchone()
                cursor.close()
                if draft_row:
                    result = draft_row['results']
                    if isinstance(result, dict):
                        result['clip_id'] = draft_row['clip_id']
                        result['clip_url'] = draft_row['clip_url']
                    return result
                logger.debug(f"No cached result found for match ID: {match_id}")
                return None

        except Exception as e:
            logger.error(f"Error getting clip result by match ID: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def get_latest_draft_for_match(self, match_id: str) -> Optional[Dict[str, Any]]:
        """Fetch the most recent draft-state result for a given match_id.

        Returns the cached results JSON where results->>'is_draft' = 'true'.
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't fetch draft for match")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for fetching draft for match")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            query = f"""
            SELECT clip_id, clip_url, results
            FROM {self.results_table}
            WHERE match_id = %s
              AND (results->>'is_draft')::boolean = TRUE
            ORDER BY processed_at DESC
            LIMIT 1
            """
            cursor.execute(query, (match_id,))
            row = cursor.fetchone()
            cursor.close()

            if row:
                # Attach clip metadata for callers that need it
                try:
                    res = row['results'] if isinstance(row['results'], dict) else {}
                    res['clip_id'] = row.get('clip_id')
                    res['clip_url'] = row.get('clip_url')
                    return res
                except Exception:
                    return row['results']
            return None
        except Exception as e:
            logger.error(f"Error getting latest draft for match: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def check_for_match_processing(self, match_id: str) -> Optional[Dict[str, Any]]:
        """
        Check if a match is already being processed or has a successful result.

        Args:
            match_id: The Dota 2 match ID

        Returns:
            A dictionary with information about the status of the match processing:
            - found: True if match is found in queue or results
            - status: Status of processing (completed, pending, processing, failed)
            - clip_id: Clip ID if applicable
            - request_id: Request ID if the match is in the queue
            None if there's an error or match isn't being processed
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't check match processing status")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for match processing check")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            # First check for a completed non-draft result.
            #
            # A row only counts as "completed" if it actually carries heroes. A draft
            # attempt on a frame the detector rejects still writes a row shaped like
            # {is_draft: false, heroes: absent} — without the heroes check that empty
            # row short-circuits the later strategy clip, throwing away a capture that
            # did contain the roster panel (observed on match 8916340932).
            query = f"""
            SELECT clip_id FROM {self.results_table}
            WHERE match_id = %s
              AND COALESCE((results->>'is_draft')::boolean, FALSE) = FALSE
              AND jsonb_array_length(COALESCE(results->'heroes', '[]'::jsonb)) > 0
            ORDER BY processed_at DESC
            LIMIT 1
            """
            cursor.execute(query, (match_id,))
            result_row = cursor.fetchone()

            # If we found a non-draft result, return it as completed
            if result_row:
                return {
                    'found': True,
                    'status': 'completed',
                    'clip_id': result_row['clip_id']
                }

            # If no completed result, check if there's an active queue entry
            query = f"""
            SELECT request_id, clip_id, status FROM {self.queue_table}
            WHERE match_id = %s AND status IN ('pending', 'processing')
            ORDER BY
                CASE
                    WHEN status = 'processing' THEN 0
                    WHEN status = 'pending' THEN 1
                END,
                created_at ASC
            LIMIT 1
            """
            cursor.execute(query, (match_id,))
            queue_row = cursor.fetchone()

            # If found in queue, return the status
            if queue_row:
                return {
                    'found': True,
                    'status': queue_row['status'],
                    'clip_id': queue_row.get('clip_id'),
                    'request_id': queue_row['request_id']
                }

            # Check for failed requests
            query = f"""
            SELECT request_id, clip_id FROM {self.queue_table}
            WHERE match_id = %s AND status = 'failed'
            ORDER BY completed_at DESC
            LIMIT 1
            """
            cursor.execute(query, (match_id,))
            failed_row = cursor.fetchone()

            if failed_row:
                return {
                    'found': True,
                    'status': 'failed',
                    'clip_id': failed_row.get('clip_id'),
                    'request_id': failed_row['request_id']
                }

            # If no completed non-draft result, check if a draft-only result exists
            query = f"""
            SELECT clip_id FROM {self.results_table}
            WHERE match_id = %s
              AND COALESCE((results->>'is_draft')::boolean, FALSE) = TRUE
            ORDER BY processed_at DESC
            LIMIT 1
            """
            cursor.execute(query, (match_id,))
            draft_row = cursor.fetchone()

            if draft_row:
                logger.info(f"Found draft-only result for match ID: {match_id}")
                return {
                    'found': True,
                    'status': 'draft',
                    'clip_id': draft_row['clip_id']
                }

            # No match found in results or queue
            return {
                'found': False
            }

        except Exception as e:
            logger.error(f"Error checking match processing status: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def save_clip_result(self, clip_id: str, clip_url: str, result: Dict[str, Any], processing_time_seconds: Optional[float] = None, match_id: Optional[str] = None) -> bool:
        """
        Save clip processing result to the database.

        Args:
            clip_id: The Twitch clip ID
            clip_url: The Twitch clip URL
            result: The hero detection result to cache
            processing_time_seconds: Processing time in seconds (optional)
            match_id: The Dota 2 match ID (optional)

        Returns:
            True if successful, False otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't save clip result")
            return False

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for saving clip result")
                return False
            cursor = conn.cursor()

            cursor.execute(f"""
            INSERT INTO {self.results_table} (
                clip_id, clip_url, results, processing_time_seconds, match_id, processed_at
            ) VALUES (
                %s, %s, %s, %s, %s, NOW()
            )
            ON CONFLICT (clip_id) DO UPDATE SET
                    clip_url = EXCLUDED.clip_url,
                results = EXCLUDED.results,
                processing_time_seconds = EXCLUDED.processing_time_seconds,
                match_id = EXCLUDED.match_id,
                processed_at = NOW()
            """, (
                    clip_id,
                    clip_url,
                json.dumps(result),
                    processing_time_seconds,
                    match_id,
                ))

            conn.commit()
            cursor.close()
            return True

        except Exception as e:
            logger.error(f"Error saving clip result: {str(e)}")
            logger.error(traceback.format_exc())
            if conn:
                conn.rollback()
            return False
        finally:
            if conn:
                self._return_connection(conn)

    def get_average_processing_time(self, request_type: str = 'clip') -> float:
        """
        Get the average processing time for clips or streams.

        Args:
            request_type: Type of request ('clip' or 'stream')

        Returns:
            Average processing time in seconds, or default if no data
        """
        if not self._initialized and not self.initialize():
            return 10.0  # Default value if DB not initialized

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for getting average processing time")
                return 15.0 if request_type == 'clip' else 25.0
            cursor = conn.cursor()

            if request_type == 'stream':
                # For stream requests, get average from queue table for completed stream requests
                query = f"""
                SELECT AVG(EXTRACT(EPOCH FROM (completed_at - started_at))) as avg_time
                FROM {self.queue_table}
                WHERE request_type = 'stream'
                AND status = 'completed'
                AND started_at IS NOT NULL
                AND completed_at IS NOT NULL
                """
            else:
                # For clip requests, use the processing_time_seconds column
                query = f"""
                SELECT AVG(processing_time_seconds) as avg_time
                FROM {self.results_table}
                WHERE processing_time_seconds IS NOT NULL
                """

            cursor.execute(query)
            result = cursor.fetchone()
            cursor.close()

            if result and result[0] is not None:
                avg_time = float(result[0])
                logger.info(f"Average processing time for {request_type} requests: {avg_time:.2f} seconds")
                return avg_time
            else:
                # Default values if no data available
                default_time = 15.0 if request_type == 'clip' else 25.0
                logger.info(f"No processing time data available, using default: {default_time:.2f} seconds")
                return default_time

        except Exception as e:
            logger.error(f"Error getting average processing time: {str(e)}")
            # Default values if error
            return 15.0 if request_type == 'clip' else 25.0
        finally:
            if conn:
                self._return_connection(conn)

    def is_request_in_queue(self, request_type: str, clip_id: Optional[str] = None,
                            stream_username: Optional[str] = None) -> Optional[Dict[str, Any]]:
        """
        Check if a request with the same clip_id or stream_username is already in the queue.

        Args:
            request_type: Type of request ('clip' or 'stream')
            clip_id: The Twitch clip ID (for clip requests)
            stream_username: Twitch username (for stream requests)

        Returns:
            The queue entry if found, None otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't check queue")
            return None

        if request_type == 'clip' and not clip_id:
            return None
        if request_type == 'stream' and not stream_username:
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for checking if request is in queue")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            query = None
            params = None

            if request_type == 'clip':
                query = f"""
                SELECT * FROM {self.queue_table}
                WHERE request_type = 'clip' AND clip_id = %s AND status in ('pending', 'processing')
                ORDER BY created_at DESC
                LIMIT 1
                """
                params = (clip_id,)
            elif request_type == 'stream':
                query = f"""
                SELECT * FROM {self.queue_table}
                WHERE request_type = 'stream' AND stream_username = %s AND status in ('pending', 'processing')
                ORDER BY created_at DESC
                LIMIT 1
                """
                params = (stream_username,)

            if query and params:
                cursor.execute(query, params)
                queue_entry = cursor.fetchone()
                cursor.close()

                if queue_entry:
                    logger.info(f"Found existing {request_type} request in queue: {queue_entry['request_id']}")
                    return dict(queue_entry)

                return None
            else:
                return None

        except Exception as e:
            logger.error(f"Error checking if request is in queue: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def add_to_queue(self,
                    request_type: str,
                    clip_id: Optional[str] = None,
                    clip_url: Optional[str] = None,
                    stream_username: Optional[str] = None,
                    num_frames: int = 3,
                    debug: bool = False,
                    force: bool = False,
                    include_image: bool = True,
                    match_id: Optional[str] = None,
                    only_draft: bool = False) -> Tuple[str, Dict[str, Any]]:
        """
        Add a request to the processing queue.

        Args:
            request_type: Type of request ('clip' or 'stream')
            clip_id: The Twitch clip ID (for clip requests)
            clip_url: The Twitch clip URL (for clip requests)
            stream_username: The Twitch username (for stream requests)
            num_frames: Number of frames to capture (for stream requests)
            debug: Enable debug mode
            force: Force reprocessing even if cached
            include_image: Include image URL in the result
            match_id: The Dota 2 match ID (optional, for clip requests)

        Returns:
            Tuple of (request_id, queue_info)
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't add to queue")
            return str(uuid.uuid4()), {}

        # Check if match_id / only_draft columns exist
        has_match_id_column = False
        has_only_draft_column = False
        conn = None
        try:
            conn = self._get_connection()
            if conn is not None:
                cursor = conn.cursor()
                cursor.execute("""
                SELECT column_name FROM information_schema.columns
                WHERE table_name = 'processing_queue' AND column_name = 'match_id'
                """)
                has_match_id_column = cursor.fetchone() is not None
                cursor.execute("""
                SELECT column_name FROM information_schema.columns
                WHERE table_name = 'processing_queue' AND column_name = 'only_draft'
                """)
                has_only_draft_column = cursor.fetchone() is not None
                cursor.close()
            else:
                logger.warning("Failed to get connection for checking queue columns")
        except Exception as e:
            logger.warning(f"Error checking for match_id column: {e}")
            # Continue anyway, we'll handle it in the query
        finally:
            if conn:
                self._return_connection(conn)

        # Validate request type. 'clip_in_game' is a clip whose frame is the live
        # in-game HUD bar (vs the pre-game screens) — treated as a clip everywhere
        # storage/validation branches on request type.
        if request_type not in ('clip', 'clip_in_game', 'stream'):
            logger.error(f"Invalid request type: {request_type}")
            return str(uuid.uuid4()), {}

        # Check parameters based on request type
        if request_type in ('clip', 'clip_in_game') and not clip_url:
            logger.error("Missing clip_url for clip request")
            return str(uuid.uuid4()), {}
        elif request_type == 'stream' and not stream_username:
            logger.error("Missing stream_username for stream request")
            return str(uuid.uuid4()), {}

        # Generate a unique request ID
        request_id = str(uuid.uuid4())

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for adding to queue")
                return str(uuid.uuid4()), {}
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            # Check if there's already a pending or processing request for this clip/stream
            if request_type in ('clip', 'clip_in_game') and clip_id:
                # Consider only_draft flag when deduping queued clip requests
                if has_only_draft_column:
                    query = f"""
                    SELECT * FROM {self.queue_table}
                    WHERE clip_id = %s AND status IN ('pending', 'processing') AND COALESCE(only_draft, FALSE) = %s
                    LIMIT 1
                    """
                    cursor.execute(query, (clip_id, only_draft))
                else:
                    query = f"""
                    SELECT * FROM {self.queue_table}
                    WHERE clip_id = %s AND status IN ('pending', 'processing')
                    LIMIT 1
                    """
                    cursor.execute(query, (clip_id,))
                existing = cursor.fetchone()
                if existing:
                    # Return the existing request info
                    cursor.close()
                    logger.info(f"Returning existing queue entry for clip ID: {clip_id}")
                    # Let the finally block return the connection
                    return existing['request_id'], {**dict(existing), 'deduplicated': True}

                # If this is a draft-only request and we already have a draft queued/processing for the same match, reuse it
                if has_match_id_column and has_only_draft_column and match_id and only_draft:
                    query = f"""
                    SELECT * FROM {self.queue_table}
                    WHERE match_id = %s AND status IN ('pending', 'processing') AND COALESCE(only_draft, FALSE) = TRUE
                    ORDER BY created_at DESC
                    LIMIT 1
                    """
                    cursor.execute(query, (str(match_id),))
                    existing_match_draft = cursor.fetchone()
                    if existing_match_draft:
                        cursor.close()
                        logger.info(f"Found existing draft request for match {match_id} in queue ({existing_match_draft['request_id']}), returning it instead of enqueuing a duplicate")
                        return existing_match_draft['request_id'], {**dict(existing_match_draft), 'deduplicated': True}
            elif request_type == 'stream' and stream_username:
                query = f"""
                SELECT * FROM {self.queue_table}
                WHERE stream_username = %s AND status IN ('pending', 'processing')
                LIMIT 1
                """
                cursor.execute(query, (stream_username,))
                existing = cursor.fetchone()
                if existing:
                    # Return the existing request info
                    cursor.close()
                    logger.info(f"Returning existing queue entry for stream: {stream_username}")
                    # Let the finally block return the connection
                    return existing['request_id'], {**dict(existing), 'deduplicated': True}

            # Calculate position and estimated wait time
            cursor.execute(f"SELECT COUNT(*) FROM {self.queue_table} WHERE status = 'pending'")
            position = cursor.fetchone()['count'] + 1

            # Get average processing time
            avg_time = self.get_average_processing_time(request_type)
            estimated_wait_seconds = position * avg_time

            # Calculate estimated completion time
            now = datetime.now()
            estimated_completion_time = now + timedelta(seconds=estimated_wait_seconds)

            # Insert the new request
            if has_match_id_column and has_only_draft_column:
                query = f"""
                INSERT INTO {self.queue_table} (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, status,
                    created_at, position, estimated_completion_time, estimated_wait_seconds, match_id, only_draft
                )
                VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s)
                RETURNING *
                """
                cursor.execute(query, (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, 'pending',
                    now, position, estimated_completion_time, estimated_wait_seconds, match_id, only_draft
                ))
            elif has_match_id_column and not has_only_draft_column:
                query = f"""
                INSERT INTO {self.queue_table} (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, status,
                    created_at, position, estimated_completion_time, estimated_wait_seconds, match_id
                )
                VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s)
                RETURNING *
                """
                cursor.execute(query, (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, 'pending',
                    now, position, estimated_completion_time, estimated_wait_seconds, match_id
                ))
            else:
                # Fallback without match_id if column doesn't exist yet
                query = f"""
                INSERT INTO {self.queue_table} (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, status,
                    created_at, position, estimated_completion_time, estimated_wait_seconds
                )
                VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s)
                RETURNING *
                """
                cursor.execute(query, (
                    request_id, clip_id, clip_url, stream_username, num_frames,
                    debug, force, include_image, request_type, 'pending',
                    now, position, estimated_completion_time, estimated_wait_seconds
                ))

            # Get the inserted row
            result = cursor.fetchone()
            conn.commit()
            cursor.close()

            logger.info(f"Added {request_type} request to queue: {request_id}")
            return request_id, dict(result)

        except Exception as e:
            logger.error(f"Error adding to queue: {str(e)}")
            logger.error(traceback.format_exc())
            if conn:
                conn.rollback()
            return request_id, {}
        finally:
            if conn:
                self._return_connection(conn)

    def update_queue_status(
        self,
        request_id: str,
        status: str,
        result_id: Optional[str] = None,
        failure_reason: Optional[str] = None,
    ) -> bool:
        """
        Update the status of a queued request.

        Args:
            request_id: The request ID
            status: New status ('pending', 'processing', 'completed', 'failed')
            result_id: ID of the result (for completed requests)
            failure_reason: 'transient' (sweep-eligible) or 'permanent' (skip).
                Only written when status='failed'; the auto-replay sweep
                requires failure_reason='transient' so untagged rows are
                excluded fail-safe.

        Returns:
            True if successful, False otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't update queue")
            return False

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for updating queue status")
                return False
            cursor = conn.cursor()

            now = datetime.now()

            # Update fields based on status
            if status == 'processing':
                query = f"""
                UPDATE {self.queue_table}
                SET status = %s, started_at = %s
                WHERE request_id = %s
                """
                cursor.execute(query, (status, now, request_id))
            elif status == 'failed':
                query = f"""
                UPDATE {self.queue_table}
                SET status = %s, completed_at = %s, result_id = %s, failure_reason = %s
                WHERE request_id = %s
                """
                cursor.execute(query, (status, now, result_id, failure_reason, request_id))
            elif status == 'completed':
                query = f"""
                UPDATE {self.queue_table}
                SET status = %s, completed_at = %s, result_id = %s
                WHERE request_id = %s
                """
                cursor.execute(query, (status, now, result_id, request_id))
            else:
                query = f"""
                UPDATE {self.queue_table}
                SET status = %s
                WHERE request_id = %s
                """
                cursor.execute(query, (status, request_id))

            # If a request is completed or failed, update positions for all pending requests
            if status in ('completed', 'failed'):
                update_positions_query = f"""
                UPDATE {self.queue_table} AS q
                SET position = q.position - 1,
                    estimated_wait_seconds = q.estimated_wait_seconds -
                    (SELECT COALESCE(AVG(EXTRACT(EPOCH FROM (completed_at - started_at))), 15)
                     FROM {self.queue_table}
                     WHERE status = 'completed' AND request_type = t.request_type
                     LIMIT 1),
                    estimated_completion_time = NOW() +
                    (interval '1 second' * (q.position - 1) *
                    (SELECT COALESCE(AVG(EXTRACT(EPOCH FROM (completed_at - started_at))), 15)
                     FROM {self.queue_table}
                     WHERE status = 'completed' AND request_type = t.request_type
                     LIMIT 1))
                FROM {self.queue_table} AS t
                WHERE q.request_id = t.request_id
                AND q.status = 'pending'
                AND q.position > 1
                """
                cursor.execute(update_positions_query)

            conn.commit()
            cursor.close()

            logger.info(f"Updated queue status for request {request_id}: {status}")
            return True

        except Exception as e:
            logger.error(f"Error updating queue status: {str(e)}")
            logger.error(traceback.format_exc())
            if conn:
                conn.rollback()
            return False
        finally:
            if conn:
                self._return_connection(conn)

    def requeue_for_retry(
        self,
        request_id: str,
        delay_seconds: int = 60,
        max_retries: int = 6,
    ) -> bool:
        """Re-queue a transiently failed request so a future worker pass can retry it.

        Returns True if the row was flipped back to 'pending' (caller should NOT then
        mark it failed); returns False if max_retries is already exceeded (caller
        should fall through to update_queue_status(..., 'failed')).

        The conditional UPDATE makes the bump atomic — concurrent workers can't
        race the retry budget past the cap.
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't requeue request")
            return False

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for requeueing")
                return False
            cursor = conn.cursor()
            # Bump retry_count and flip back to pending only if we haven't blown
            # the budget. The WHERE clause's retry_count < max_retries check is
            # what enforces the cap atomically.
            query = f"""
            UPDATE {self.queue_table}
            SET status = 'pending',
                started_at = NULL,
                retry_count = COALESCE(retry_count, 0) + 1,
                not_before = CURRENT_TIMESTAMP + (%s * interval '1 second')
            WHERE request_id = %s
              AND COALESCE(retry_count, 0) < %s
            """
            cursor.execute(query, (delay_seconds, request_id, max_retries))
            requeued = cursor.rowcount > 0
            conn.commit()
            cursor.close()
            if requeued:
                logger.info(
                    f"Re-queued request {request_id} for retry in {delay_seconds}s"
                )
            return requeued
        except Exception as e:
            logger.error(f"Error re-queueing request {request_id}: {e}")
            logger.error(traceback.format_exc())
            if conn:
                conn.rollback()
            return False
        finally:
            if conn:
                self._return_connection(conn)

    def fetch_recent_failed_clips(
        self,
        window: str = '2 hours',
        max_retry_count: int = 6,
        limit: int = 50,
    ) -> list:
        """Return failed clip queue rows that should be auto-replayed.

        Picks rows where:
          - status='failed' and created within `window`
          - failure_reason='transient' — decode crashes and no-players-detected
            payloads tag themselves 'permanent' and are skipped here, matching
            the worker's "non-transient errors fail immediately" contract
          - retry budget not yet exhausted
          - request_type is a clip variant (not stream)
          - the match has no successful row in clip_results yet (so we don't
            re-fetch a clip whose match was already covered by a sibling phase)

        The sliding window bounds the work — once a row ages out we stop trying.
        Order by created_at so the oldest failures get the next retry slot first.

        Budget sizing: recovering a clip that was submitted while Twitch was
        still transcoding has been observed to take ~25 min, but the old
        budget (retry_count < 3 over 1h) only gave ~15 min of practical
        coverage at the 300s sweep cadence. 6 retries over 2h covers the
        observed lag with headroom; max_retries on requeue_for_retry must stay
        in step with max_retry_count or the wider budget here is dead code.
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't fetch failed clips")
            return []

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for fetching failed clips")
                return []
            cursor = conn.cursor(cursor_factory=RealDictCursor)
            query = f"""
            SELECT q.request_id, q.clip_id, q.match_id, q.request_type,
                   COALESCE(q.retry_count, 0) AS retry_count
            FROM {self.queue_table} q
            WHERE q.status = 'failed'
              AND q.failure_reason = 'transient'
              AND q.request_type IN ('clip', 'clip_in_game')
              AND q.created_at > now() - (%s)::interval
              AND COALESCE(q.retry_count, 0) < %s
              AND q.match_id IS NOT NULL
              AND NOT EXISTS (
                SELECT 1 FROM {self.results_table} r
                WHERE r.match_id = q.match_id
              )
            ORDER BY q.created_at ASC
            LIMIT %s
            """
            cursor.execute(query, (window, max_retry_count, limit))
            rows = [dict(r) for r in cursor.fetchall()]
            cursor.close()
            return rows
        except Exception as e:
            logger.error(f"Error fetching recent failed clips: {e}")
            logger.error(traceback.format_exc())
            return []
        finally:
            if conn:
                self._return_connection(conn)

    def get_queue_status(self, request_id: str) -> Optional[Dict[str, Any]]:
        """
        Get the current status of a queued request.

        Args:
            request_id: The request ID

        Returns:
            Queue status information if found, None otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't get queue status")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for getting queue status")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            query = f"""
            SELECT * FROM {self.queue_table}
            WHERE request_id = %s
            """
            cursor.execute(query, (request_id,))

            queue_info = cursor.fetchone()
            cursor.close()

            if queue_info:
                # Convert to regular dict and format datetime objects
                queue_dict = dict(queue_info)
                for key, value in queue_dict.items():
                    if isinstance(value, datetime):
                        queue_dict[key] = value.isoformat()

                logger.info(f"Retrieved queue status for request {request_id}: {queue_dict['status']}")
                return queue_dict
            else:
                logger.warning(f"No queue entry found for request ID: {request_id}")
                return None

        except Exception as e:
            logger.error(f"Error getting queue status: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def get_next_pending_request(self) -> Optional[Dict[str, Any]]:
        """
        Get the next pending request from the queue.

        Returns:
            Next pending request if available, None otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't get next request")
            return None

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for getting next pending request")
                return None
            cursor = conn.cursor(cursor_factory=RealDictCursor)

            # not_before is set when a transient failure re-queues a request,
            # so the next worker doesn't immediately re-attempt while Twitch GQL
            # is still lagging. NULL means "ready now".
            query = f"""
            SELECT * FROM {self.queue_table}
            WHERE status = 'pending'
              AND (not_before IS NULL OR not_before <= CURRENT_TIMESTAMP)
            ORDER BY position ASC
            LIMIT 1
            """
            cursor.execute(query)

            request = cursor.fetchone()
            cursor.close()

            if request:
                logger.info(f"Retrieved next pending request: {request['request_id']}")
                return dict(request)
            else:
                logger.debug("No pending requests in queue")
                return None

        except Exception as e:
            logger.error(f"Error getting next pending request: {str(e)}")
            logger.error(traceback.format_exc())
            return None
        finally:
            if conn:
                self._return_connection(conn)

    def is_queue_processing(self) -> bool:
        """
        Check if there's currently a request being processed.

        Returns:
            True if a request is being processed, False otherwise
        """
        if not self._initialized and not self.initialize():
            logger.warning("PostgreSQL not initialized, can't check queue status")
            return False

        conn = None
        try:
            conn = self._get_connection()
            if conn is None:
                logger.error("Failed to get database connection for checking if queue is processing")
                return False
            cursor = conn.cursor()

            query = f"""
            SELECT COUNT(*) FROM {self.queue_table}
            WHERE status = 'processing'
            """
            cursor.execute(query)

            count = cursor.fetchone()[0]
            cursor.close()

            # Log the result more explicitly
            if count > 0:
                logger.debug(f"Found {count} request(s) with 'processing' status")
            else:
                logger.debug("No requests currently being processed")

            return count > 0

        except Exception as e:
            logger.error(f"Error checking if queue is processing: {str(e)}")
            logger.error(traceback.format_exc())
            return False
        finally:
            if conn:
                self._return_connection(conn)

# Create a singleton instance
db_client = PostgresClient()
