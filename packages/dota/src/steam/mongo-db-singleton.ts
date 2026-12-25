import { logger } from '@dotabod/shared-utils'
import { MongoClient } from 'mongodb'
import type { Db } from 'mongodb'
import retry from 'retry'

class MongoDBSingleton {
  clientPromise: Promise<Db> | null = null
  // Store the MongoClient object
  mongoClient: MongoClient | null = null

  async connect(): Promise<Db> {
    if (this.clientPromise) {
      return await this.clientPromise
    }

    this.clientPromise = new Promise((resolve, reject) => {
      const operation = retry.operation({
        // Exponential backoff factor
        factor: 3,
        // Maximum retry timeout (60 seconds)
        maxTimeout: 60 * 1000,
        // Minimum retry timeout (1 second)
        minTimeout: 1 * 1000,
        retries: 5,
      })

      operation.attempt(async (currentAttempt) => {
        try {
          const mongoURL = process.env.MONGO_URL!
          const client = await MongoClient.connect(mongoURL)
          // Store the MongoClient object
          this.mongoClient = client

          resolve(client.db())
        } catch (error: unknown) {
          logger.info('Retrying mongo connection', { currentAttempt })
          // If the retry operation has been exhausted, reject the promise with the error
          if (operation.retry(error as Error)) {
            return
          }
          reject(error)
        }
      })
    })

    return await this.clientPromise
  }

  close(): void {
    // for now, don't close, because we call mongo so often i think it will
    // cause more problems than it solves
    // if (this.mongoClient) {
    //   await this.mongoClient.close()
    // }
  }
}

export default new MongoDBSingleton()
